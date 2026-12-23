//! `budget_sampler` (2-01 S6; ADR-0001 §8, §9, §12): accepted bytes per
//! organization and lane, raw hourly quota counts, key usage and the budget
//! snapshot that ingestion reads every 2 s.
//!
//! A task inside every ingestion instance, active on the holder of the
//! session advisory lock `(10601, 5)` on a dedicated `budget_sampler`
//! connection (see [`run`]):
//!
//! * start of a leadership: fail-closed state check, the ⊥ `sampler_cursor`
//!   of a fresh generation 1, then the signed recount of `org_accepted_bytes`
//!   between `journal_cursor` and `sampler_cursor` on a separate read-only
//!   session (10 min bounds); no snapshot row is written before it;
//! * every 5 s one cycle: `T_k`, the horizon read of §8 (`txid < h`, bottom
//!   shapes without a lower predicate), server-side aggregation of at most
//!   the cycle limits, then one short write transaction (counters, NULL-safe
//!   cursor CAS, heartbeat, global and organization snapshot rows with one
//!   `written_at`, [`SamplerCycleHook`]) under the lock; a cycle cut by its
//!   limits is followed at once by the next (catch-up, at most 20 s);
//! * key accounting through `journal.key_stats()` and the hourly size audit.
//!
//! The admission limits ([`limits()`]) and the lane rule ([`Lane`]) are shared
//! with the snapshot reader in `journal_pg`. Events are closed catalog
//! events ([`SamplerEvent`]); a cancel path does not exist (CI checks the sources).
mod adaptive;
mod anomaly;
mod anomaly_delivery;
mod anomaly_frontier;
mod anomaly_walk;
mod audit;
mod config;
mod cursor_lag;
mod cycle;
mod error;
mod events;
mod hook;
mod hooks;
mod horizon;
mod keys;
mod lane;
mod leader;
mod limits;
mod maintenance;
mod mirror;
pub(crate) mod mirror_rows;
mod monitored;
mod pacing;
mod quota;
mod quota_cache;
mod quota_windows;
mod recount;
mod refusal;
mod replay_depth;
mod runner;
pub mod seed;
mod seed_state;
mod sql;
mod start;
mod transaction;
mod types;
mod unpublished;
mod volume;

pub use audit::{AuditKind, AuditThresholds, mismatch};
pub use config::{
    AUDIT_EVERY, CLOSED_KEY_EVERY, CYCLE_BYTES, CYCLE_INTERVAL, CYCLE_ROWS, ConfigError,
    INSTANCE_ID_SETTING, KEY_REFRESH, SNAPSHOT_REREAD, SamplerConfig, SamplerTimings,
    VOLUME_BYTES_SETTING, parse_volume_bytes,
};
pub use error::{HookError, SamplerError};
pub use events::SamplerEvent;
pub use hook::{CyclePublication, NoQuotaRows, SamplerCycleHook};
#[cfg(feature = "test-hooks")]
pub use hooks::SamplerTestHooks;
pub use horizon::{HorizonRing, rows_lag};
pub use keys::{KEY_USAGE_TTL, KeyPlanner, KeyTask};
pub use lane::{LANE_SQL, Lane};
pub use leader::SESSION_USER;
pub use limits::{
    FREE_MIN_BYTES, HORIZON_ALERT, HORIZON_STALLED_ALL, KEY_ROW_BYTES, Limits,
    SNAPSHOT_FUTURE_TOLERANCE, SNAPSHOT_MAX_AGE, exhausted, limits, volume_low,
};
pub use monitored::run;
#[cfg(feature = "test-hooks")]
pub use monitored::run_with_test_hooks;
pub use pacing::CATCH_UP_BOUND;
pub use quota::QuotaRows;
pub use quota_windows::QuotaWindow;
pub use recount::{Interval, LaneBytes, RecountError, combine, interval};
pub use refusal::SessionRefusal;
pub use types::{
    AwaitReason, Cursor, CycleDelta, Meta, Origin, Position, Readiness, SamplerState, SeedState,
    readiness,
};
pub use unpublished::{UNPUBLISHED_LIMIT, UnpublishedOrganizations};
pub use volume::{FreeSource, Mode};
