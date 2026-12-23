//! The one restore-position core (ADR-0001 §4а, §8; metering.md «Эпохи»;
//! Final review seam 0-37). The ledger consumer, the worker
//! (`metrilark_processing::restore_position`) and the restore entrypoint of
//! 4-07 (`metrilark_ops::restore::core`) all use this code: it lives in the
//! lowest crate so the other two can re-export it.
//!
//! Pure: nothing here reads or writes a database. Only the restore
//! entrypoint turns a normalized position into `ledger_set_epoch` and the
//! journal mirror.

mod cut;
mod identity;
mod purge;
mod rebase;
#[cfg(test)]
mod vectors;

use thiserror::Error;
use uuid::Uuid;

use crate::types::{Origin, Position};

pub use cut::{MAX_PROOF_BODY_BYTES, ProofCapture, SuffixCoverage, VerifiedCut};
pub use identity::{
    EdgeExposure, RawFate, identity_replay_allowed, monotone_highwater, raw_fate,
    suffix_covers_received,
};
pub use purge::cleanup_allowed;
pub use rebase::{
    min_raw_before_normalization, normalize_then_worker_min, rebase_position,
    refuse_forced_advance_below_c, restore_floor_requires_processed_ancestry, worker_min,
};

/// Dataset + activation binding checked before any tuple comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RestoreOrigin {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
}

impl From<RestoreOrigin> for Origin {
    fn from(value: RestoreOrigin) -> Self {
        // Epoch is rewritten by the CP rebase; mirror apply supplies the new one.
        Origin {
            dataset_id: value.dataset_id,
            activation_id: value.activation_id,
            epoch: 0,
        }
    }
}

/// Exact journal tuple `(txid, seq)`, ordered as the journal orders it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JournalPos {
    pub txid: u64,
    pub seq: i64,
}

impl JournalPos {
    pub const fn new(txid: u64, seq: i64) -> Self {
        Self { txid, seq }
    }
}

impl From<JournalPos> for Position {
    fn from(value: JournalPos) -> Self {
        Position {
            txid: value.txid,
            seq: value.seq,
        }
    }
}

/// Certified processed highwater C plus complete frozen survivor suffix S > C.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenCutView {
    pub parent: RestoreOrigin,
    pub child: RestoreOrigin,
    /// Processed certificate C (H).
    pub certified: JournalPos,
    /// Complete post-promotion survivor suffix positions S > C, sorted ascending.
    pub suffix: Vec<JournalPos>,
}

/// A consumer cursor before independent normalization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumerCursor {
    pub origin: RestoreOrigin,
    pub position: Option<JournalPos>,
    pub accepted_at_present: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedCursor {
    pub origin: RestoreOrigin,
    pub position: Option<JournalPos>,
    /// Known position without `accepted_at` → first cycle skips time pruning.
    pub skip_time_pruning: bool,
}

/// Every refusal is CLOSED: the restore stops and nothing is rewritten.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum RestorePositionError {
    #[error("consumer origin is foreign/sibling/unbound before tuple comparison")]
    OriginClosed,
    #[error("min before independent normalization is forbidden")]
    MinBeforeNormalization,
    #[error("position minimum requires evidence")]
    EmptyMin,
    #[error("forced advance of p<C is forbidden")]
    ForcedAdvance,
    #[error("restore_floor without processed ancestry is not a certificate")]
    RestoreFloorNotCertificate,
    #[error("suffix coverage is unknown or mixed")]
    CoverageClosed,
    #[error("suffix proof is missing, truncated, over its cap or out of space")]
    ProofClosed,
    #[error("suffix is not strictly ascending above C")]
    SuffixInvalid,
    #[error("child next-xid frontier is not above max(H.txid, S.txid)")]
    ChildFrontierTooLow,
    #[error("processing highwater would move below its recorded value")]
    HighwaterRegressed,
    #[error("a received position above C is missing from the captured suffix")]
    SuffixMismatch,
    #[error("identity replay without an exact no-loss proof on every edge")]
    ExposureUnproven,
    #[error("cleanup above the lowest certified highwater")]
    CleanupBeyondBound,
}

/// Target origin+position written to the journal mirror after a verified
/// promote/restore CP rebase (metering.md): singleton := restored cursor,
/// history cleared by the restore entrypoint only.
pub fn mirror_after_rebase(
    normalized: &NormalizedCursor,
    target_epoch: i32,
) -> (Origin, Option<Position>) {
    (
        Origin {
            dataset_id: normalized.origin.dataset_id,
            activation_id: normalized.origin.activation_id,
            epoch: target_epoch,
        },
        normalized.position.map(Position::from),
    )
}
