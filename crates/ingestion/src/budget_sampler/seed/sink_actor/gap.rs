//! Pre-step 9 CP actuals. The actor obtains the expected header from held
//! evidence, never from the worker. Only the pinned worker supplies the
//! snapshot and rows. No recapture after a reservation, even on failure.
use super::super::{
    ArtifactKind, Binding, Closed, Cursor, OrganizationScope, Receipt, Record, encode,
    stream::DigestState, types::is_hour,
};
use super::{
    Expected, SeedStore,
    store::{BodyReader, Slot, Writer},
    verification::{HourKey, explicit_cursor, pin, valid_position},
    wire::{read_frame, write_frame},
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::UnixStream,
};
use uuid::Uuid;

const FRAME: usize = 8192;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptRef {
    pub id: Uuid,
    pub sha256: [u8; 32],
}

impl From<&Receipt> for ReceiptRef {
    fn from(receipt: &Receipt) -> Self {
        Self {
            id: receipt.receipt_id,
            sha256: receipt.envelope.sha256,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub binding: Binding,
    #[serde(deserialize_with = "explicit_cursor")]
    pub cut: Cursor,
    pub certificate_id: Uuid,
    pub certificate_sha256: [u8; 32],
    #[serde(deserialize_with = "Option::deserialize")]
    pub archive: Option<ReceiptRef>,
    pub source: ReceiptRef,
    pub overlap: ReceiptRef,
    pub exposure: ReceiptRef,
}

impl Header {
    fn validate(&self) -> Result<(), Closed> {
        self.binding.validate()?;
        self.cut.validate()?;
        if self.binding.kind != ArtifactKind::SeedGapActuals
            || self.binding.target.dataset_id != self.cut.origin.dataset_id
            || self.cut.position.is_some_and(|p| !valid_position(p))
            || self.certificate_id.is_nil()
            || self.certificate_sha256 == [0; 32]
            || [self.source, self.overlap, self.exposure]
                .into_iter()
                .chain(self.archive)
                .any(|r| r.id.is_nil() || r.sha256 == [0; 32])
        {
            return Err(Closed::Provenance);
        }
        Ok(())
    }

    /// The CP cut precedes archive and is independent of the sampler cursor
    /// shared by the two journal bodies. Check the original operation inside
    /// the source as well as both receipts and their actual bytes.
    fn check_inputs(&self, store: &SeedStore) -> Result<(), Closed> {
        let input = |kind| {
            store.pinned_input(&Binding {
                kind,
                ..self.binding.clone()
            })
        };
        let (source, first) = input(ArtifactKind::SeedSource)?;
        let Record::Source {
            operation,
            cursor,
            snapshot,
            true_hourly,
            ordinary: Some(seal),
        } = first
        else {
            return Err(Closed::Envelope);
        };
        super::certified::validate(&operation, &seal)?;
        if seal.certificate_sha256 != self.certificate_sha256
            || ReceiptRef::from(&source) != self.source
            || operation.binding(ArtifactKind::SeedGapActuals) != self.binding
            || operation.source.cp_cursor != self.cut
            || operation.source.ordinary_certificate_id != self.certificate_id
            || cursor != source.envelope.cursor
            || cursor.origin != self.cut.origin
            || cursor.position.is_some_and(|p| !valid_position(p))
            || (true_hourly && cursor.origin.epoch != 1)
            || snapshot.is_empty()
        {
            return Err(Closed::Conflict);
        }
        let (overlap, first) = input(ArtifactKind::SeedOverlap)?;
        if ReceiptRef::from(&overlap) != self.overlap || overlap.envelope.cursor != cursor {
            return Err(Closed::Conflict);
        }
        match first {
            Record::Overlap {
                operation: op,
                source: held,
                snapshot: s,
            } if op == operation && held == source && s == snapshot => Ok(()),
            Record::OverlapRecaptured {
                operation: op,
                source: held,
                source_snapshot,
                snapshot: s,
                source_sha256,
            } if op == operation
                && held == source
                && source_snapshot == snapshot
                && !s.is_empty()
                && source_sha256 == source.envelope.sha256 =>
            {
                Ok(())
            }
            _ => Err(Closed::Conflict),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub key: HourKey,
    pub open: i64,
    pub sealed: i64,
    pub late: i64,
    pub correction: i64,
}

impl Row {
    fn validate(&self, b: &Binding) -> Result<(), Closed> {
        let k = &self.key;
        if k.organization.is_nil()
            || k.project.is_nil()
            || !matches!(k.environment.as_str(), "production" | "staging")
            || !matches!(k.source.as_str(), "public_browser" | "trusted_server")
            || !is_hour(k.hour)
            || k.hour < b.scope.from_hour
            || k.hour >= b.scope.to_hour
            || matches!(b.scope.organization, OrganizationScope::One(id) if k.organization!=id)
            || self.open < 0
            || self.sealed < 0
            || self.late < 0
        {
            return Err(Closed::Dimensions);
        }
        // Four signed 64-bit inputs fit in i128 even before cancellation.
        let net = i128::from(self.open)
            + i128::from(self.sealed)
            + i128::from(self.late)
            + i128::from(self.correction);
        i64::try_from(net).map_err(|_| Closed::CountOverflow)?;
        Ok(())
    }
}

#[derive(Default)]
struct Check {
    snapshot: Option<[u8; 32]>,
    last: Option<HourKey>,
    digest: DigestState,
    sealed: bool,
}

impl Check {
    fn push(&mut self, expected: &Header, record: &Record) -> Result<(), Closed> {
        if self.sealed {
            return Err(Closed::Envelope);
        }
        match record {
            Record::GapHeader { header, snapshot }
                if self.snapshot.is_none() && *snapshot != [0; 32] =>
            {
                if **header != *expected {
                    return Err(Closed::Conflict);
                }
                self.snapshot = Some(*snapshot);
            }
            Record::GapActual { row } if self.snapshot.is_some() => {
                row.validate(&expected.binding)?;
                if self.last.as_ref().is_some_and(|last| last >= &row.key) {
                    return Err(Closed::Envelope);
                }
                self.last = Some(row.key.clone());
            }
            Record::GapSeal { rows, digest } if self.snapshot.is_some() => {
                // Both count and digest cover the header and every actual.
                let env = self.digest.envelope(expected.binding.clone(), expected.cut);
                if env.row_count != *rows || env.sha256 != *digest {
                    return Err(Closed::Envelope);
                }
                self.sealed = true;
            }
            _ => return Err(Closed::Envelope),
        }
        self.digest.add(record)
    }
}

/// A valid empty result still sends an authenticated header and a seal.
pub async fn send(
    mut stream: UnixStream,
    header: Header,
    snapshot: [u8; 32],
    rows: impl IntoIterator<Item = Row>,
) -> Result<(), Closed> {
    header.validate()?;
    let mut check = Check::default();
    let first = Record::GapHeader {
        header: Box::new(header.clone()),
        snapshot,
    };
    for record in
        std::iter::once(first).chain(rows.into_iter().map(|row| Record::GapActual { row }))
    {
        check.push(&header, &record)?;
        if encode(&record)?.len() > FRAME {
            return Err(Closed::Cap);
        }
        write_frame(&mut stream, &record).await?;
    }
    let env = check.digest.envelope(header.binding, header.cut);
    let seal = Record::GapSeal {
        rows: env.row_count,
        digest: env.sha256,
    };
    check.digest.add(&seal)?;
    write_frame(&mut stream, &seal).await?;
    stream.shutdown().await.map_err(|_| Closed::Session)
}

async fn receive(stream: UnixStream, h: &Header, file: &mut Writer) -> Result<(), Closed> {
    let mut reader = BufReader::new(stream);
    let mut check = Check::default();
    while let Some(record) = read_frame::<_, Record>(&mut reader, FRAME).await? {
        check.push(h, &record)?;
        file.add(&record)?;
    }
    if !check.sealed {
        return Err(Closed::Partial);
    }
    Ok(())
}

impl SeedStore {
    /// The launch callback is invoked only by the reservation owner.
    pub async fn capture_gap_or_replay<F>(
        &self,
        header: &Header,
        launch: impl FnOnce() -> F,
    ) -> Result<Receipt, Closed>
    where
        F: std::future::Future<Output = Result<(Expected, UnixStream), Closed>>,
    {
        header.validate()?;
        header.check_inputs(self)?;
        let pinned = match self.begin(&header.binding)? {
            Slot::Existing(receipt, _) => receipt,
            Slot::New(mut file) => {
                let collect = async {
                    let peer = launch().await?;
                    pin(&peer, &header.binding, self.recovery_roles()?.worker)?;
                    receive(peer.1, header, &mut file).await?;
                    header.check_inputs(self)
                };
                if let Err(reason) = tokio::time::timeout(super::server::SESSION_LIMIT, collect)
                    .await
                    .unwrap_or(Err(Closed::Session))
                {
                    file.abandon();
                    return Err(reason);
                }
                file.publish(header.cut)?
            }
        };
        let body = self.gap_body(header)?.ok_or(Closed::Partial)?;
        if body.receipt() != &pinned {
            return Err(Closed::Conflict);
        }
        Ok(pinned)
    }

    /// Validate the complete durable stream before exposing even its receipt.
    pub fn gap_body(&self, header: &Header) -> Result<Option<GapBody>, Closed> {
        header.validate()?;
        let b = &header.binding;
        let Some(receipt) = self.find(b.target.dataset_id, b.operation_id, b.kind)? else {
            return Ok(None);
        };
        if receipt.envelope.binding != *b || receipt.envelope.cursor != header.cut {
            return Err(Closed::Conflict);
        }
        header.check_inputs(self)?;
        self.check_body(&receipt)?;
        let open = |snapshot| -> Result<GapBody, Closed> {
            Ok(GapBody {
                inner: self.open_body(&receipt)?,
                expected: header.clone(),
                check: Check::default(),
                snapshot,
                complete: false,
            })
        };
        let mut reader = open([0; 32])?;
        while reader.next_page()?.is_some() {}
        let snapshot = reader.check.snapshot.ok_or(Closed::Partial)?;
        open(snapshot).map(Some)
    }
}

/// Replays recheck order, identity, seal and the full envelope. Consume
/// through None before making corrections.
pub struct GapBody {
    inner: BodyReader,
    expected: Header,
    check: Check,
    snapshot: [u8; 32],
    complete: bool,
}

impl std::fmt::Debug for GapBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GapBody").finish_non_exhaustive()
    }
}

impl GapBody {
    pub fn receipt(&self) -> &Receipt {
        &self.inner.receipt
    }
    pub fn snapshot(&self) -> [u8; 32] {
        self.snapshot
    }
    pub fn next_page(&mut self) -> Result<Option<Vec<Row>>, Closed> {
        if self.complete {
            return Ok(None);
        }
        let (records, done) = self.inner.page()?;
        let mut rows = Vec::new();
        for record in records {
            self.check.push(&self.expected, &record)?;
            if self.snapshot != [0; 32] && self.check.snapshot != Some(self.snapshot) {
                return Err(Closed::Conflict);
            }
            if let Record::GapActual { row } = record {
                rows.push(row);
            }
        }
        if done {
            let env = &self.receipt().envelope;
            if !self.check.sealed
                || self.check.digest.envelope(env.binding.clone(), env.cursor) != *env
            {
                return Err(Closed::Partial);
            }
            self.complete = true;
        }
        Ok(Some(rows))
    }
}

#[cfg(test)]
#[path = "gap_tests.rs"]
mod tests;

#[path = "gap_journal.rs"]
mod journal;
pub use journal::{JournalInput, PositionDigest};

/// The pre-archive header paired with the already-published source and
/// overlap. No generic producer operation can write or replace this record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prearchive {
    pub version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_window: Option<Uuid>,
    pub operation: super::super::Operation,
    pub source: Receipt,
    pub overlap: Receipt,
    pub exposure_id: Uuid,
    pub seal: metrilark_metering::restore_capture::RecoverySeal,
    pub highwater: super::super::Position,
    pub floor: chrono::DateTime<chrono::Utc>,
    pub oldest: super::super::Position,
    pub h0: chrono::DateTime<chrono::Utc>,
    pub positions: [u8; 32],
    pub suffix_count: u64,
    pub suffix_cut: Option<super::super::Position>,
    pub suffix_min: Option<chrono::DateTime<chrono::Utc>>,
    pub decision: [u8; 32],
}

impl Prearchive {
    pub fn pin(&self) -> Result<ReceiptRef, Closed> {
        use sha2::{Digest, Sha256};
        self.operation.validate()?;
        if self.live_window
            != self
                .operation
                .live_window_reference(self.source.envelope.cursor)?
        {
            return Err(Closed::Conflict);
        }
        if self.version != 1 || self.exposure_id.is_nil() || self.decision == [0; 32] {
            return Err(Closed::Provenance);
        }
        let encoded = serde_json::to_vec(self).map_err(|_| Closed::Envelope)?;
        Ok(ReceiptRef {
            id: self.exposure_id,
            sha256: Sha256::new()
                .chain_update(b"metrilark-prearchive-v1\0")
                .chain_update(encoded)
                .finalize()
                .into(),
        })
    }
}
