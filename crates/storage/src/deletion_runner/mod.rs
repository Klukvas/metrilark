//! The deletion runner's control-plane side, under `cp_deletion_runner`
//! (4-06, D-1): every SQL literal here belongs to that role. The runner core
//! is `metrilark_processing::deletion::runner` (S14); the worker runs it
//! (S21). Copy writes and fences happen only under the processing leader
//! lock: the copy store cannot refuse a second writer (S13).
pub mod advance;
pub mod copy_outbox;
pub mod cp_purge;
pub mod exports_purge;
pub mod fence;
pub mod floors;
pub mod jobs;
pub mod observe;
pub mod verify;

/// Stable codes only: neither rows nor an error's source are logged.
#[derive(Debug, thiserror::Error)]
pub enum RunnerDbError {
    #[error("deletion_runner_database")]
    Database(#[source] sqlx::Error),
    /// A column held a value outside its CHECK: a damaged control plane.
    #[error("deletion_runner_unknown_value")]
    UnknownValue,
}

impl RunnerDbError {
    pub fn code(&self) -> &'static str {
        match self {
            RunnerDbError::Database(_) => "deletion_runner_database",
            RunnerDbError::UnknownValue => "deletion_runner_unknown_value",
        }
    }
}

/// A transition function's refusal (ADR-0007; no side effects).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// `MLK01 fence_not_due`: the window is not over or a cancel is pending.
    NotDue,
    /// `MLK01 fence_held`: an unconfirmed hold covers the entity.
    Held,
    /// `MLK01 fence_not_acked`.
    NotAcked,
    /// `MLK01 verification_missing`.
    VerificationMissing,
    /// `MLK01 invalid_lifecycle_state`, `22023` stale event or `P0002`:
    /// the job moved on under the runner (cancelled, fenced by the CLI).
    Moved,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Refusal::NotDue => "fence_not_due",
            Refusal::Held => "fence_held",
            Refusal::NotAcked => "fence_not_acked",
            Refusal::VerificationMissing => "verification_missing",
            Refusal::Moved => "invalid_lifecycle_state",
        }
    }
}

/// Splits the functions' refusals from real failures.
fn refusal(error: sqlx::Error) -> Result<Refusal, RunnerDbError> {
    let known = error.as_database_error().and_then(|database| {
        match (database.code().as_deref(), database.message()) {
            (Some("MLK01"), "fence_not_due") => Some(Refusal::NotDue),
            (Some("MLK01"), "fence_held") => Some(Refusal::Held),
            (Some("MLK01"), "fence_not_acked") => Some(Refusal::NotAcked),
            (Some("MLK01"), "verification_missing") => Some(Refusal::VerificationMissing),
            (Some("MLK01"), "invalid_lifecycle_state") => Some(Refusal::Moved),
            (Some("22023"), "stale lifecycle event") => Some(Refusal::Moved),
            (Some("P0002"), _) => Some(Refusal::Moved),
            _ => None,
        }
    });
    known.ok_or(RunnerDbError::Database(error))
}
