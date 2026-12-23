//! Commit to the exact ordered plan while the actor still holds both
//! inputs. No correction is dispatched until a fresh replay has been
//! matched against the independent checkpoint, including the empty case.
use super::{
    BeforeArchive, Closed, Operation, Prearchive, PreparedGap, ReceiptRef, SeedStore, gap, proof,
    seed,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CorrectionPin {
    pub count: u64,
    pub sha256: [u8; 32],
}

impl CorrectionPin {
    pub(crate) fn valid(self) -> bool {
        // Every key needs at least the two UUIDs in one of the source
        // files. Never allocate a full vector from a peer-provided count.
        self.count <= 2 * seed::MAX_FILE_BYTES / 32 && self.sha256 != [0; 32]
    }
}

impl PreparedGap {
    pub(crate) fn commitment(
        &self,
        op: &Operation,
        source: ReceiptRef,
        archive: Option<ReceiptRef>,
        receipt: &seed::Receipt,
    ) -> Result<CorrectionPin, Closed> {
        let count = u64::try_from(self.rows.len()).map_err(|_| Closed::Cap)?;
        let mut digest = Sha256::new().chain_update(b"metrilark-gap-corrections-v1\0");
        serde_json::to_writer(
            &mut digest,
            &(
                op,
                source,
                archive,
                receipt,
                self.decision.sha256,
                count,
                &self.rows,
            ),
        )
        .map_err(|_| Closed::Envelope)?;
        let pin = CorrectionPin {
            count,
            sha256: digest.finalize().into(),
        };
        if !pin.valid() {
            return Err(Closed::Cap);
        }
        Ok(pin)
    }
}

/// A fresh, fully read actor reply. The receiver independently reconstructs
/// the proof from the pre-archive record and the worker's pinned receipt.
pub struct Amendments {
    original: Prearchive,
    archive: Option<ReceiptRef>,
    receipt: seed::Receipt,
    rows: Vec<gap::GapCorrection>,
}

impl std::fmt::Debug for Amendments {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Amendments")
            .field("count", &self.rows.len())
            .finish_non_exhaustive()
    }
}

impl Amendments {
    pub(crate) fn from_actor(
        original: Prearchive,
        archive: Option<ReceiptRef>,
        receipt: seed::Receipt,
        rows: Vec<gap::GapCorrection>,
    ) -> Self {
        Self {
            original,
            archive,
            receipt,
            rows,
        }
    }

    pub(crate) fn into_parts(self) -> (Prearchive, Vec<gap::GapCorrection>) {
        (self.original, self.rows)
    }

    pub fn reopen(
        store: &SeedStore,
        op: &Operation,
        source: ReceiptRef,
        archive: Option<ReceiptRef>,
        receipt: &seed::Receipt,
    ) -> Result<Self, Closed> {
        let (decision, _) = BeforeArchive::resume(store, op, source)?;
        let pass = decision.after_archive(store, source, archive)?;
        let batch = pass.prepare(store, receipt)?;
        Ok(Self {
            original: pass.original,
            archive,
            receipt: receipt.clone(),
            rows: batch.rows,
        })
    }

    pub(crate) fn verify(
        self,
        op: &Operation,
        source: ReceiptRef,
        archive: Option<ReceiptRef>,
        receipt: &seed::Receipt,
        expected: CorrectionPin,
    ) -> Result<PreparedGap, Closed> {
        if self.archive != archive
            || self.receipt != *receipt
            || receipt.envelope.binding != op.binding(seed::ArtifactKind::SeedGapActuals)
            || receipt.envelope.cursor != op.source.cp_cursor
            || !expected.valid()
            || self.rows.len() as u64 != expected.count
            || self.rows.windows(2).any(|w| w[0].key >= w[1].key)
        {
            return Err(Closed::Conflict);
        }
        let (before, _) = BeforeArchive::from_record(self.original, op, source)?;
        let batch = PreparedGap {
            decision: before.decision,
            proof: proof(&before.header, before.h0, ReceiptRef::from(receipt))?,
            rows: self.rows,
        };
        if batch.commitment(op, source, archive, receipt)? != expected {
            return Err(Closed::Conflict);
        }
        Ok(batch)
    }
}
