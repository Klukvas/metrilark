//! `metrilark journal-guard` (2-01 S4, ADR-0001 §3, §7, §9, §12): the
//! durability mode of journal-pg, the reaper and the free-space heartbeat.
//!
//! One tick per second on the node the guard is attached to:
//!
//! * on a standby (`pg_is_in_recovery()`) nothing is changed or written; the
//!   node role is checked every tick and a promoted node is reconciled first;
//! * start-up reconciliation compares the effective `synchronous_standby_names`
//!   with the last `durability_log` row (see [`startup::reconcile`]);
//! * entry: 10 s without a synchronous streaming standby, or an
//!   `ingest_writer` COMMIT waiting for SyncRep over 10 s. The degraded row is
//!   appended first (`from_lsn` = last observed synchronous flush), then
//!   `ALTER SYSTEM SET synchronous_standby_names = ''` and `pg_reload_conf()`:
//!   the published mode is always a superset of the actual one;
//! * return: 60 s of streaming with flush lag < 16 MiB and at least 5 min
//!   after the previous entry. The parameter is restored first, `to_lsn` is
//!   sampled once the standby is synchronous again, and the synchronous row
//!   (`to_lsn`, `caught_up_lsn`) is appended only after its flush reached it;
//! * reaper: `pg_terminate_backend`, never `pg_cancel_backend`;
//! * heartbeat: `statvfs` of the PGDATA volume into `journal.guard_disk`;
//! * retention: `durability_log` rows older than 13 months, the last row stays.
//!
//! Events carry static codes and numbers only (see [`GuardEvent`]); the
//! heartbeat, the empty parameter and the open degradation are also gauges
//! (see [`gauges`]); with `network_mode: none` they are also written as a
//! node_exporter textfile (see [`Textfile`]).
mod disk;
mod events;
pub mod gauges;
mod machine;
mod runner;
mod sql;
mod startup;
mod textfile;
mod timings;

pub use events::{GuardEvent, format_lsn, is_sqlstate};
pub use machine::{Action, EntryCause, Machine, Mode, Observation};
pub use runner::{GuardConfig, run};
pub use sql::{RecoveryObservation, recovery_observation, writer_sessions};
pub use startup::{AllowDegraded, LastRow, Reconcile, STANDBY_NAMES, reconcile};
pub use textfile::{InvalidTarget, Textfile, render as render_textfile};
pub use timings::{GuardTimings, RETURN_LAG_BYTES};

/// Fatal refusals: the process exits with a non-zero code and changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GuardError {
    /// `synchronous_standby_names` is neither `''` nor `'journal_standby'`.
    #[error("journal_guard_unknown_standby_names")]
    UnknownParameter,
    /// Not the actual `journal_guard` LOGIN or not `synchronous_commit = local`.
    #[error("journal_guard_session_invariant")]
    SessionInvariant(&'static str),
}

impl GuardError {
    pub const fn code(self) -> &'static str {
        match self {
            Self::UnknownParameter => "journal_guard_unknown_standby_names",
            Self::SessionInvariant(_) => "journal_guard_session_invariant",
        }
    }
}
