//! The steps of `deleting.purging` and the check of `deleting.verifying`
//! (ADR-0007 п. 13): `journal_purge` → `exports_purge` → ClickHouse mutations
//! → `control_plane_purge`, then verify. The runner keeps no step cursor: it
//! runs them in order every cycle and each step answers `Done` at once when
//! its work is already done, so a restart resumes at the first unfinished one.
use metrilark_storage::deletion_runner::jobs::OpenJob;
use std::future::Future;
use std::pin::Pin;

pub type StepFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, StepError>> + Send + 'a>>;

/// A failed step, by stable code; it goes to `deletion_job.last_error`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{code}")]
pub struct StepError {
    pub code: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    /// Nothing of the job is left for this step.
    Done,
    /// Work remains for a later cycle (outside the window, a mutation running).
    Pending,
}

/// One idempotent purge step.
pub trait Step: Send + Sync {
    /// Stable name, for reports.
    fn name(&self) -> &'static str;
    /// Whether the step concerns the job at all (a key job has no
    /// `journal_purge` but still checks late export uploads).
    fn applies(&self, job: &OpenJob) -> bool;
    fn run<'a>(&'a self, job: &'a OpenJob) -> StepFuture<'a, StepOutcome>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Nothing found: the proof `deletion_job.verification` keeps.
    Proven(serde_json::Value),
    /// Rows came back (a late zombie INSERT): the job returns to purging and
    /// the finding, in the proof's shape with `found`, is kept on the job.
    RowsFound(serde_json::Value),
    /// The check has not run yet (outside the window).
    Pending,
}

/// The `deleting.verifying` check (ADR-0007 п. 12).
pub trait Verifier: Send + Sync {
    fn verify<'a>(&'a self, job: &'a OpenJob) -> StepFuture<'a, Verdict>;
}
