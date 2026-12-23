//! In-process fixture only. This is not an OS-authenticated production sink.
use super::stream::DigestState;
use super::{
    ArtifactKind, Binding, Closed, Cursor, LedgerRow, MAX_BUFFER_BYTES, MAX_STORE_BYTES, PAGE_ROWS,
    ReadRequest, Readback, Receipt, Record, SeedControlPlane, SeedSink, SeedStream, encode,
};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::time::Instant;

#[derive(Clone, Debug)]
enum Stored {
    Partial,
    Complete(Box<Receipt>, Vec<Record>),
}

#[derive(Clone, Debug, Default)]
pub struct MemorySeedSink {
    store: Arc<Mutex<BTreeMap<(uuid::Uuid, ArtifactKind), Stored>>>,
    fail_next_put: Arc<Mutex<Option<ArtifactKind>>>,
}

impl MemorySeedSink {
    pub fn new() -> Self {
        Self::default()
    }
    /// Fail inside put before reserving the slot, as an actor unavailable before publication.
    pub fn fail_next_put(&self, kind: ArtifactKind) -> Result<(), Closed> {
        *self.fail_next_put.lock().map_err(|_| Closed::Partial)? = Some(kind);
        Ok(())
    }
    pub fn mark_partial(&self, binding: &Binding) -> Result<(), Closed> {
        self.store
            .lock()
            .map_err(|_| Closed::Partial)?
            .insert((binding.operation_id, binding.kind), Stored::Partial);
        Ok(())
    }
    pub fn remove(&self, binding: &Binding) -> Result<(), Closed> {
        self.store
            .lock()
            .map_err(|_| Closed::Partial)?
            .remove(&(binding.operation_id, binding.kind));
        Ok(())
    }
    pub fn records(&self, binding: &Binding) -> Result<Vec<Record>, Closed> {
        let store = self.store.lock().map_err(|_| Closed::Partial)?;
        match store.get(&(binding.operation_id, binding.kind)) {
            Some(Stored::Complete(receipt, records)) if receipt.envelope.binding == *binding => {
                Ok(records.clone())
            }
            _ => Err(Closed::Partial),
        }
    }
}

impl super::stream::authority::Sealed for MemorySeedSink {}

impl SeedSink for MemorySeedSink {
    async fn put(
        &mut self,
        binding: &Binding,
        stream: &mut (impl SeedStream + Send),
    ) -> Result<Receipt, Closed> {
        binding.validate()?;
        {
            let mut failure = self.fail_next_put.lock().map_err(|_| Closed::Partial)?;
            if *failure == Some(binding.kind) {
                *failure = None;
                return Err(Closed::InjectedCrash);
            }
        }
        let key = (binding.operation_id, binding.kind);
        let existing = {
            let mut store = self.store.lock().map_err(|_| Closed::Partial)?;
            match store.get(&key) {
                Some(Stored::Partial) => return Err(Closed::Partial),
                Some(value) => Some(value.clone()),
                None => {
                    store.insert(key, Stored::Partial);
                    None
                }
            }
        };
        let mut digest = DigestState::default();
        let mut records = Vec::new();
        while let Some(record) = stream.next().await? {
            digest.add(&record)?;
            records.push(record);
        }
        let cursor = stream.cursor()?;
        cursor.validate()?;
        let envelope = digest.envelope(binding.clone(), cursor);
        if let Some(Stored::Complete(receipt, original)) = existing {
            if receipt.envelope != envelope || original != records {
                return Err(Closed::Conflict);
            }
            return Ok(*receipt);
        }
        let receipt_id = crate::journal_readback::derived_uuid(
            "metrilark-seed-fixture-v1",
            &[
                &binding.operation_id.to_string(),
                &format!("{:?}", binding.kind),
            ],
        );
        let receipt = Receipt {
            receipt_id,
            envelope,
        };
        let mut store = self.store.lock().map_err(|_| Closed::Partial)?;
        let used: u64 = store
            .values()
            .filter_map(|v| match v {
                Stored::Complete(r, _) => Some(r.envelope.byte_count),
                Stored::Partial => None,
            })
            .sum();
        if used
            .checked_add(receipt.envelope.byte_count)
            .ok_or(Closed::Cap)?
            > MAX_STORE_BYTES
        {
            return Err(Closed::Cap);
        }
        store.insert(key, Stored::Complete(Box::new(receipt.clone()), records));
        Ok(receipt)
    }
    async fn readback(
        &mut self,
        request: &ReadRequest,
        offset: u64,
    ) -> Result<Option<Readback>, Closed> {
        let binding = match request {
            ReadRequest::Slot(binding) => binding,
            ReadRequest::Receipt(receipt) => &receipt.envelope.binding,
        };
        let store = self.store.lock().map_err(|_| Closed::Partial)?;
        let Some(value) = store.get(&(binding.operation_id, binding.kind)) else {
            return Ok(None);
        };
        let Stored::Complete(receipt, records) = value else {
            return Err(Closed::Partial);
        };
        if receipt.envelope.binding != *binding
            || matches!(request,ReadRequest::Receipt(expected) if expected!=receipt.as_ref())
        {
            return Err(Closed::Conflict);
        }
        let start = usize::try_from(offset).map_err(|_| Closed::Envelope)?;
        if start > records.len() {
            return Err(Closed::Partial);
        }
        let mut page = Vec::new();
        let mut bytes = 0;
        for record in records.iter().skip(start).take(PAGE_ROWS as usize) {
            let count = encode(record)?.len();
            if bytes + count > MAX_BUFFER_BYTES {
                break;
            }
            bytes += count;
            page.push(record.clone());
        }
        let next_offset = offset + page.len() as u64;
        Ok(Some(Readback {
            receipt: receipt.as_ref().clone(),
            records: page,
            next_offset,
            complete: next_offset == records.len() as u64,
        }))
    }
}

/// Fake CP source. Each attempt (`ready`) may take one planned failure:
/// `Some(0)` fails `start`, `Some(n)` fails the read after `n` rows.
/// `fetches` counts complete snapshots; a second one is refused.
#[derive(Clone, Debug)]
pub struct CountingControlPlane {
    pub cursor: Cursor,
    pub rows: Vec<LedgerRow>,
    pub unavailable_attempts: usize,
    pub failures: VecDeque<usize>,
    pub attempts: Arc<Mutex<Vec<Instant>>>,
    pub starts: Arc<AtomicUsize>,
    pub fetches: Arc<AtomicUsize>,
    /// Sessions released; the producer ends every attempt with one.
    pub releases: Arc<AtomicUsize>,
    fail_at: Option<usize>,
    next_row: Option<usize>,
}

impl CountingControlPlane {
    pub fn new(cursor: Cursor, rows: Vec<LedgerRow>) -> Self {
        Self {
            cursor,
            rows,
            unavailable_attempts: 0,
            failures: VecDeque::new(),
            attempts: Arc::default(),
            starts: Arc::default(),
            fetches: Arc::default(),
            releases: Arc::default(),
            fail_at: None,
            next_row: None,
        }
    }
}

impl SeedControlPlane for CountingControlPlane {
    async fn ready(&mut self) -> Result<(), Closed> {
        self.attempts
            .lock()
            .map_err(|_| Closed::Partial)?
            .push(Instant::now());
        self.next_row = None;
        if self.unavailable_attempts > 0 {
            self.unavailable_attempts -= 1;
            return Err(Closed::CpUnavailable);
        }
        self.fail_at = self.failures.pop_front();
        Ok(())
    }
    async fn start(&mut self, expected: Cursor) -> Result<(), Closed> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        if self.fetches.load(Ordering::SeqCst) != 0 {
            return Err(Closed::Conflict);
        }
        if self.fail_at == Some(0) {
            return Err(Closed::CpUnavailable);
        }
        if expected != self.cursor {
            return Err(Closed::FinalReceipt);
        }
        self.next_row = Some(0);
        Ok(())
    }
    async fn next(&mut self) -> Result<Option<LedgerRow>, Closed> {
        let index = self.next_row.ok_or(Closed::Session)?;
        if self.fail_at == Some(index) {
            return Err(Closed::CpUnavailable);
        }
        let Some(row) = self.rows.get(index) else {
            self.next_row = None;
            self.fetches.fetch_add(1, Ordering::SeqCst);
            return Ok(None);
        };
        self.next_row = Some(index + 1);
        Ok(Some(row.clone()))
    }
    fn release(&mut self) {
        self.next_row = None;
        self.releases.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Debug)]
pub struct RecordsStream {
    pub records: VecDeque<Record>,
    pub cut: Cursor,
}
impl SeedStream for RecordsStream {
    async fn next(&mut self) -> Result<Option<Record>, Closed> {
        Ok(self.records.pop_front())
    }
    fn cursor(&self) -> Result<Cursor, Closed> {
        Ok(self.cut)
    }
}
