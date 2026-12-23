//! A frozen cut the restore may act on (ADR-0001 §4а, §9): complete
//! post-promotion coverage, a whole proof body within its safety cap, and a
//! strictly ascending suffix above C. Anything less is CLOSED.

use super::{FrozenCutView, JournalPos, RestorePositionError};

/// Safety cap of one operation's proof body (ADR-0001: ≤ 256 MiB). Reaching
/// it closes the operation; it is not a budget and never truncates a proof.
pub const MAX_PROOF_BODY_BYTES: u64 = 256 * 1024 * 1024;

/// What the capture of S covered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuffixCoverage {
    /// The full post-promotion suffix of every partition.
    Complete,
    /// Some partitions were not inventoried, or not after closing writers.
    Unknown,
    /// Pieces of different captures; never a proof.
    Mixed,
}

/// How the proof body of S was written outside PGDATA.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofCapture {
    /// Written, fsynced and read back whole: its length and row count.
    Complete {
        body_bytes: u64,
        rows: u64,
    },
    NoSpace,
    Truncated,
}

/// A cut that passed every proof check; only these reach the entrypoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedCut {
    cut: FrozenCutView,
}

impl VerifiedCut {
    pub fn verify(
        cut: FrozenCutView,
        coverage: SuffixCoverage,
        proof: ProofCapture,
    ) -> Result<Self, RestorePositionError> {
        if coverage != SuffixCoverage::Complete {
            return Err(RestorePositionError::CoverageClosed);
        }
        match proof {
            ProofCapture::Complete { body_bytes, rows }
                if body_bytes <= MAX_PROOF_BODY_BYTES
                    && u64::try_from(cut.suffix.len()) == Ok(rows) => {}
            _ => return Err(RestorePositionError::ProofClosed),
        }
        if cut.parent.dataset_id != cut.child.dataset_id {
            return Err(RestorePositionError::OriginClosed);
        }
        let mut previous = cut.certified;
        for position in &cut.suffix {
            if *position <= previous {
                return Err(RestorePositionError::SuffixInvalid);
            }
            previous = *position;
        }
        Ok(Self { cut })
    }

    pub fn cut(&self) -> &FrozenCutView {
        &self.cut
    }

    /// The highest position the cut names: the last S member, else C.
    pub fn top(&self) -> JournalPos {
        self.cut
            .suffix
            .last()
            .copied()
            .unwrap_or(self.cut.certified)
    }

    /// The child's next xid must be strictly above `max(H.txid, S.txid)`, so
    /// no new child row can sort into the frozen cut.
    pub fn check_child_frontier(&self, next_txid: u64) -> Result<(), RestorePositionError> {
        if next_txid > self.top().txid {
            Ok(())
        } else {
            Err(RestorePositionError::ChildFrontierTooLow)
        }
    }
}
