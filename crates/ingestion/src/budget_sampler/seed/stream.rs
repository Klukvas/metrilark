//! Bounded typed pull-stream boundary. Only the trusted actor implements durable storage.
use std::future::Future;

use super::types::{
    Binding, Closed, Cursor, Envelope, FinalLedgerReceipt, LedgerRow, MAX_BUFFER_BYTES,
    MAX_FILE_BYTES, Marker, Operation, PAGE_ROWS, QuotaKey, QuotaRow, Receipt, RetainedRow,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case", deny_unknown_fields)]
pub enum Record {
    Source {
        operation: Operation,
        cursor: Cursor,
        snapshot: String,
        true_hourly: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ordinary: Option<Box<metrilark_metering::restore_capture::RecoverySeal>>,
    },
    Quota {
        row: QuotaRow,
    },
    PriorSeed {
        marker: Marker,
        input: Receipt,
    },
    FoldedKey {
        key: QuotaKey,
    },
    Hourly {
        row: QuotaRow,
    },
    Retained {
        row: RetainedRow,
    },
    /// For an organization-scoped gap the journal reader knows all
    /// positions but cannot see tenant identities. Match the first-hour
    /// scan without sending another tenant's dimensions or counts.
    OutsideOrganization {
        position: super::Position,
    },
    Overlap {
        operation: Operation,
        source: Receipt,
        snapshot: String,
    },
    /// A new snapshot proved the immutable old quota image unchanged before
    /// recapturing an absent overlap slot. The original source is never rewritten.
    OverlapRecaptured {
        operation: Operation,
        source: Receipt,
        source_snapshot: String,
        snapshot: String,
        source_sha256: [u8; 32],
    },
    Input {
        operation: Operation,
        source: Receipt,
        ledger: FinalLedgerReceipt,
    },
    Ledger {
        row: LedgerRow,
    },
    Suffix {
        row: RetainedRow,
    },
    Cut {
        cursor: Cursor,
    },
    GapHeader {
        header: Box<super::sink_actor::gap::Header>,
        snapshot: [u8; 32],
    },
    GapActual {
        row: super::sink_actor::gap::Row,
    },
    GapSeal {
        rows: u64,
        digest: [u8; 32],
    },
    VerificationSeal {
        rows: u64,
        digest: [u8; 32],
    },
    VerificationPart {
        part: Box<super::sink_actor::verification::Part>,
    },
    Verification {
        marker: Marker,
    },
}

pub fn encode(record: &Record) -> Result<Vec<u8>, Closed> {
    let mut bytes = serde_json::to_vec(record).map_err(|_| Closed::Envelope)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_BUFFER_BYTES {
        return Err(Closed::Cap);
    }
    Ok(bytes)
}

/// The actor reserves a create-once slot *before* pulling. Interrupted slots remain
/// partial and cannot be retried by executing the stream again. The producer
/// therefore buffers and checks the CP snapshot before it opens the input slot.
pub trait SeedStream {
    fn next(&mut self) -> impl Future<Output = Result<Option<Record>, Closed>> + Send;
    fn cursor(&self) -> Result<Cursor, Closed>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadRequest {
    Slot(Binding),
    Receipt(Receipt),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Readback {
    pub receipt: Receipt,
    /// Ordered complete records starting at the requested record offset.
    pub records: Vec<Record>,
    pub next_offset: u64,
    pub complete: bool,
}

/// No paths, commands or arbitrary artifact names cross this interface. The
/// production adapter (4-07) authenticates PID/UID/op and enforces durable fsync,
/// no-replace publication, store/free-space caps and readback. Absence is distinct
/// from a partial/unavailable body, which must be an error.
/// `Send` futures throughout, so a restore built on the sink can run on a
/// spawned task.
pub trait SeedSink: authority::Sealed {
    fn put(
        &mut self,
        binding: &Binding,
        stream: &mut (impl SeedStream + Send),
    ) -> impl Future<Output = Result<Receipt, Closed>> + Send;
    fn readback(
        &mut self,
        request: &ReadRequest,
        offset: u64,
    ) -> impl Future<Output = Result<Option<Readback>, Closed>> + Send;
}

pub(crate) mod authority {
    pub trait Sealed {}
}

#[derive(Clone, Debug)]
pub(crate) struct DigestState {
    digest: Sha256,
    rows: u64,
    bytes: u64,
}

impl Default for DigestState {
    fn default() -> Self {
        Self {
            digest: Sha256::new(),
            rows: 0,
            bytes: 0,
        }
    }
}

impl DigestState {
    pub fn add(&mut self, record: &Record) -> Result<(), Closed> {
        let bytes = encode(record)?;
        self.bytes = self
            .bytes
            .checked_add(bytes.len() as u64)
            .ok_or(Closed::Cap)?;
        self.rows = self.rows.checked_add(1).ok_or(Closed::Cap)?;
        if self.bytes > MAX_FILE_BYTES {
            return Err(Closed::Cap);
        }
        self.digest.update(&bytes);
        Ok(())
    }
    pub fn envelope(&self, binding: Binding, cursor: Cursor) -> Envelope {
        Envelope {
            binding,
            cursor,
            row_count: self.rows,
            byte_count: self.bytes,
            sha256: self.digest.clone().finalize().into(),
        }
    }
}

/// Hashes every replayed byte again; a receipt alone is never evidence.
#[derive(Debug)]
pub(crate) struct Replay {
    receipt: Receipt,
    offset: u64,
    digest: DigestState,
    done: bool,
}

impl Replay {
    pub fn new(receipt: Receipt) -> Result<Self, Closed> {
        receipt.envelope.binding.validate()?;
        receipt.envelope.cursor.validate()?;
        if receipt.receipt_id.is_nil() || receipt.envelope.byte_count > MAX_FILE_BYTES {
            return Err(Closed::Envelope);
        }
        Ok(Self {
            receipt,
            offset: 0,
            digest: DigestState::default(),
            done: false,
        })
    }
    pub async fn page(&mut self, sink: &mut impl SeedSink) -> Result<Option<Vec<Record>>, Closed> {
        if self.done {
            return Ok(None);
        }
        let page = sink
            .readback(&ReadRequest::Receipt(self.receipt.clone()), self.offset)
            .await?
            .ok_or(Closed::Partial)?;
        if page.receipt != self.receipt
            || page.records.len() > PAGE_ROWS as usize
            || page.next_offset != self.offset + page.records.len() as u64
            || (page.records.is_empty() && !page.complete)
        {
            return Err(Closed::Partial);
        }
        let mut page_bytes = 0usize;
        for record in &page.records {
            page_bytes = page_bytes
                .checked_add(encode(record)?.len())
                .ok_or(Closed::Cap)?;
            if page_bytes > MAX_BUFFER_BYTES {
                return Err(Closed::Cap);
            }
            self.digest.add(record)?;
        }
        self.offset = page.next_offset;
        if page.complete {
            let actual = self.digest.envelope(
                self.receipt.envelope.binding.clone(),
                self.receipt.envelope.cursor,
            );
            if actual != self.receipt.envelope {
                return Err(Closed::Envelope);
            }
            self.done = true;
        }
        Ok(Some(page.records))
    }
}
