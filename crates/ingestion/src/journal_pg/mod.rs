//! PostgreSQL journal writer engine of 2-01 S3 (ADR-0001 §5–§7, §12).
//!
//! One ingest transaction per call, owned end to end by [`PgJournalEngine`]:
//!
//! 1. BEGIN is sent only within 2 s of the complete body (monotonic clock);
//! 2. `SET LOCAL statement_timeout` 5 s, then `journal.lock_keys` as the first
//!    statement touching data: primary `received_at = clock_timestamp()` is
//!    sampled before waiting for the sorted advisory locks;
//! 3. after the locks: journal origin and session invariants, then a fresh
//!    READ COMMITTED lookup (candidate C, bind-only, one statement per group,
//!    `[received_at − W, received_at + 1 h)`, W = 96 h / 168 h);
//! 4. the caller's resolver turns the raw matches into an [`InsertPlan`]; the
//!    engine refuses plans outside the locked domain or not insert-if-absent;
//! 5. keys and records are inserted atomically (column INSERT, `seq`/`txid`
//!    from DEFAULT), `statement_timeout` is set to 0, then COMMIT;
//! 6. ACK only if COMMIT returned within 25 s of the body and, with or
//!    without inserts, the standby flush LSN barrier passed (≤ 2 s); the
//!    barrier is skipped only under a fresh published degradation that the
//!    transaction itself read after the locks (2-01 S4).
//!
//! The engine never sends CancelRequest: SQLx has no cancel path. A timeout
//! while a statement or COMMIT is in flight drops that future and physically
//! discards the connection (no return to the pool); so do EOF, a dropped
//! future and an unknown COMMIT, which are reported, never acknowledged (a
//! late COMMIT has no ACK path). Known refusals (server error reply or engine
//! check, nothing in flight) and deadlines reached between statements roll
//! back within 1 s and release the connection; a session invariant refusal
//! closes it instead (role defaults live as long as the session).
//!
//! The budget snapshot reader and its pure admission verdict (2-01 S6) live in
//! [`BudgetSnapshotReader`] and [`evaluate`]; 2-02 wires them to HTTP.
//!
//! The 2-02 adapter implements its `JournalWriter` on top of [`PgJournalEngine`]
//! and maps [`EngineError::disposition`] onto its closed 503 taxonomy.
mod attempt;
mod budget;
mod budget_eval;
mod deadlines;
mod engine;
mod error;
mod hooks;
mod keys;
mod lease;
mod local_delta;
mod plan;
mod sql;
mod types;

pub(crate) use budget::read as read_budget_snapshot;
pub use budget::{
    BudgetSnapshot, BudgetSnapshotReader, GlobalBudget, Observation, OrganizationBudget, QuotaCell,
    QuotaCount, freshness,
};
pub use budget_eval::{BudgetRefusal, BudgetSignals, evaluate, signals};
pub use deadlines::Deadlines;
pub use engine::PgJournalEngine;
pub use error::{Disposition, EngineError, Persistence, Reason, RetryClass, WriteFailure};
#[cfg(feature = "test-hooks")]
pub use hooks::{AfterLocks, Gate, Step, TestHooks, Trace};
pub use keys::{
    BUSINESS_WINDOW_HOURS, EVENT_WINDOW_HOURS, MAX_LOCK_KEYS, business_lock_hash, event_lock_hash,
};
pub use local_delta::{CountedBoundary, LocalDelta};
pub(crate) use sql::parse_lsn;
pub use types::{
    AckDurability, BusinessGroup, BusinessKeyInsert, DurabilityBarrier, EventGroup, EventKeyInsert,
    InsertPlan, JournalOrigin, KeyMatchRows, KeyRequest, PayloadFormat, RecordInsert, ResolveInput,
    StoredBusinessKey, StoredEventKey, WriteOutcome, WriteRequest,
};
