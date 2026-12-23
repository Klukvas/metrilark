//! Journal consumer protocol (ADR-0001 §8): read, LSN barrier, CAS, cycle.
//!
//! SQL literals in this tree are the closed `processing_queries` registry
//! (scripts/ci/journal_policy.json). The worker binary registers the job in S5.

pub mod barrier;
mod build;
pub mod cas;
mod covered;
pub mod cycle;
pub mod durability;
pub mod leader;
pub mod read;
pub mod receipt;
pub mod restart;
pub mod restart_tracker;
pub mod watermark;

pub use barrier::{BarrierError, require_flush_lsn, wait_for_flush};
pub use cas::{
    CasError, CommitArgs, EXPOSURE_KEYS, ExposureMode, ExposureV1, OrgBytesDelta, apply_org_bytes,
    begin_cas_txn, commit_processing, commit_txn, require_org_limit, reset_worker_restart,
    rollback_txn,
};
pub use cycle::{
    CycleDeps, CycleError, durable_ch_before_cas, run_once, trim_packet, trim_packet_with_clock,
    write_checkpoint_only,
};
pub use durability::{DurabilityError, published_degraded};
pub use leader::{
    LeaderError, LeaderSession, LeaderTurn, cursor_registry_seq, processing_leader_try,
};
pub use read::{
    CursorPosition, HighwaterView, LoadedEvent, LowerShape, Origin, ReadError, SnapshotMeta,
    TimestampState, accepted_at_lower_bound, close_snapshot, event_select_sql, fetch_events,
    lower_shape, open_snapshot, validate_snapshot_origins,
};
pub use receipt::CycleReceipt;
pub use restart::{RestartError, RestartState, bump as bump_restart, load as load_restart};
pub use restart_tracker::{
    JournalPosition, PositionStarts, RestartTracker, StartContext, row_after_cas,
};
pub use watermark::WatermarkRing;
