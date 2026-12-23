//! Worker-side restore position: overlap → independent normalize → `min`
//! under the processing leader lock (ADR-0006 §10 / Final review seam 0-37).
//!
//! The code is the one shared core of `metrilark_metering::restore_position`
//! (4-07 S12): the worker, the ledger and the restore entrypoint rebase the
//! same way and share one set of vectors. Nothing here lowers
//! `journal_cursor`; the restore CLI of 4-07 applies the computed position.

pub use metrilark_metering::restore_position::{
    ConsumerCursor, FrozenCutView, JournalPos, NormalizedCursor, RestoreOrigin,
    RestorePositionError, min_raw_before_normalization, normalize_then_worker_min, rebase_position,
    worker_min,
};
