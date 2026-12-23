//! The deletion runner's cycle (ADR-0007 п. 5, 11, 13; 4-06 S14). Once a
//! minute, under the processing leader lock it shares with the day builder:
//! copy the outbox, apply cancels the copy holds and the control plane lost,
//! fence due jobs whose `scheduled` is in the copy, ack fenced jobs whose
//! registry entries are in the copy and behind the journal cursor, run the
//! purge steps, then verify. The worker runs it inside
//! [`super::cycle::DeletionCycle`] (S21).
//!
//! Single writer: the copy store cannot refuse a second writer (Garage
//! ignores `If-None-Match`, S13), so the outbox is drained and jobs are
//! fenced only with a [`Leader`] proof, which exists only after the journal
//! session confirmed the lock in this cycle.
//!
//! The cycle holds the leader turn throughout, so a step must not wait: it
//! starts its work and answers `Pending` until the work is done.
use super::ack::{AckClock, JournalSide, cursor_passed};
use super::ch::MaintError;
use super::copy::{CopyVerdict, CopyView, cancelled_at};
use super::retry;
pub use super::retry::{EXHAUSTED_RETRY_AFTER, RETRY_AFTER};
use super::steps::{Step, StepOutcome, Verdict, Verifier};
use super::verify::proof::is_finding;
use crate::journal::LeaderError;
use chrono::{DateTime, Utc};
use metrilark_storage::deletion_runner::advance::{Advance, advance, record_verification};
use metrilark_storage::deletion_runner::copy_outbox::drain;
use metrilark_storage::deletion_runner::fence::{
    cancel_from_copy, fence, record_ack, registry_in_copy, registry_seqs,
};
use metrilark_storage::deletion_runner::jobs::{
    self, JobKind, JobState, MAX_ATTEMPTS, OpenJob, clear_failures, held, last_failed_at,
    record_failure,
};
use metrilark_storage::deletion_runner::verify::last_verification;
use metrilark_storage::deletion_runner::{Refusal, RunnerDbError};
use metrilark_storage::lifecycle_copy::CopyStore;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

/// Cycle period (ADR-0007 п. 13).
pub const TICK: Duration = Duration::from_secs(60);
/// Outbox rows copied per cycle.
pub const DRAIN_LIMIT: usize = 500;

/// Stable codes only, like everything the runner reports.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("{}", .0.code())]
    Database(#[from] RunnerDbError),
    #[error("deletion_runner_journal")]
    Journal(#[from] LeaderError),
    #[error("{}", .0.code())]
    Clock(#[from] MaintError),
}

impl RunnerError {
    pub fn code(&self) -> &'static str {
        match self {
            RunnerError::Database(error) => error.code(),
            RunnerError::Journal(_) => "deletion_runner_journal",
            RunnerError::Clock(error) => error.code(),
        }
    }
}

/// What one cycle did; the caller turns `alerts` into log lines and metrics.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TickReport {
    pub paused: bool,
    /// Another process leads: nothing was written.
    pub contended: bool,
    pub copied: usize,
    pub cancelled_from_copy: Vec<Uuid>,
    pub fenced: Vec<Uuid>,
    pub acked: Vec<Uuid>,
    pub advanced: Vec<(Uuid, Advance)>,
    pub held: Vec<Uuid>,
    pub failed: Vec<(Uuid, &'static str)>,
    /// Alert codes, with the job they concern when there is one.
    pub alerts: Vec<(&'static str, Option<Uuid>)>,
    /// Jobs out of attempts this cycle tries again (the daily try).
    pub exhausted_retries: Vec<ExhaustedRetry>,
}

/// The daily try of a job out of attempts, once per stored failure: the
/// caller logs id, kind and count, so the retry shows on a stand. No names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExhaustedRetry {
    pub job: Uuid,
    pub kind: JobKind,
    pub attempts: i32,
    /// `None` for a row that failed before the column existed.
    pub last_failed_at: Option<DateTime<Utc>>,
}

impl TickReport {
    fn alert(&mut self, code: &'static str, job: Option<Uuid>) {
        self.alerts.push((code, job));
    }
}

/// Proof that this cycle's journal session holds the processing leader lock.
/// Private: only [`confirm`] makes one.
struct Leader(());

async fn confirm(journal: &mut impl JournalSide) -> Result<Option<Leader>, RunnerError> {
    Ok(journal.lead().await?.then_some(Leader(())))
}

pub struct Runner<C: AckClock> {
    cp: sqlx::PgPool,
    store: Arc<dyn CopyStore>,
    clock: C,
    steps: Vec<Box<dyn Step>>,
    verifier: Box<dyn Verifier>,
    retry_after: Mutex<HashMap<Uuid, DateTime<Utc>>>,
    reported: Mutex<retry::Reported>,
}

impl<C: AckClock> std::fmt::Debug for Runner<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runner").finish_non_exhaustive()
    }
}

impl<C: AckClock> Runner<C> {
    /// `cp` is the `cp_deletion_runner` pool; `steps` in purge order.
    pub fn new(
        cp: sqlx::PgPool,
        store: Arc<dyn CopyStore>,
        clock: C,
        steps: Vec<Box<dyn Step>>,
        verifier: Box<dyn Verifier>,
    ) -> Self {
        Self {
            cp,
            store,
            clock,
            steps,
            verifier,
            retry_after: Mutex::new(HashMap::new()),
            reported: Mutex::new(retry::Reported::default()),
        }
    }

    /// One cycle. `now` is the worker's clock, used only to skip jobs whose
    /// window is open or that wait after a failure; the functions recheck.
    pub async fn tick(
        &self,
        journal: &mut impl JournalSide,
        now: DateTime<Utc>,
    ) -> Result<TickReport, RunnerError> {
        let mut report = TickReport::default();
        if jobs::paused(&self.cp).await? {
            report.paused = true;
            return Ok(report);
        }
        let Some(leader) = confirm(journal).await? else {
            report.contended = true;
            return Ok(report);
        };
        self.copy_outbox(&leader, &mut report).await;
        let open = jobs::open_jobs(&self.cp).await?;
        let holds = jobs::holds(&self.cp).await?;
        let copy = self.copy_view(&open, &mut report).await;
        for job in &open {
            if held(job, &holds) {
                report.held.push(job.id);
                continue;
            }
            if !self.due(job, now, &mut report).await? {
                continue;
            }
            match job.state {
                JobState::Scheduled => {
                    self.scheduled(&leader, job, copy.as_ref(), now, &mut report)
                        .await?;
                }
                JobState::Fenced => self.fenced(&leader, journal, job, &mut report).await?,
                JobState::Purging => self.purging(job, now, &mut report).await?,
                JobState::Verifying => self.verifying(job, now, &mut report).await?,
            }
        }
        Ok(report)
    }

    async fn copy_outbox(&self, _leader: &Leader, report: &mut TickReport) {
        match drain(&self.cp, &*self.store, DRAIN_LIMIT).await {
            Ok(drained) => report.copied = drained.written + drained.repeated,
            // The rows stay; the lag alert (> 5 min) watches them. Purging
            // goes on: it needs only entries already in the copy.
            Err(error) => report.alert(error.code(), None),
        }
    }

    /// The copy's `lifecycle/` keys, read only when a job waits for a fence.
    async fn copy_view(&self, open: &[OpenJob], report: &mut TickReport) -> Option<CopyView> {
        if !open.iter().any(|job| job.state == JobState::Scheduled) {
            return None;
        }
        match CopyView::load(&*self.store).await {
            Ok(view) => Some(view),
            Err(error) => {
                report.alert(error.code(), None);
                None
            }
        }
    }

    async fn scheduled(
        &self,
        leader: &Leader,
        job: &OpenJob,
        copy: Option<&CopyView>,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<(), RunnerError> {
        // Without the copy nothing is fenced: fail closed.
        let Some(copy) = copy else { return Ok(()) };
        let due = !job.cancel_pending && job.purge_after <= now;
        match copy.verdict(job.id, job.lifecycle_seq) {
            CopyVerdict::Cancel { lifecycle_seq } => {
                self.cancel_from_copy(job, lifecycle_seq, report).await
            }
            CopyVerdict::NotInCopy => {
                if due {
                    report.alert("fence_copy_missing", Some(job.id));
                }
                Ok(())
            }
            CopyVerdict::Fence if due => self.fence(leader, job, report).await,
            CopyVerdict::Fence => Ok(()),
        }
    }

    async fn cancel_from_copy(
        &self,
        job: &OpenJob,
        lifecycle_seq: i64,
        report: &mut TickReport,
    ) -> Result<(), RunnerError> {
        let at = match cancelled_at(&*self.store, job.id, lifecycle_seq).await {
            Ok(Some(at)) => at,
            Ok(None) => {
                report.alert("lifecycle_copy_cancel_unreadable", Some(job.id));
                return Ok(());
            }
            Err(error) => {
                report.alert(error.code(), Some(job.id));
                return Ok(());
            }
        };
        match cancel_from_copy(&self.cp, job.id, lifecycle_seq, at).await? {
            Ok(()) => {
                report.cancelled_from_copy.push(job.id);
                report.alert("lifecycle_cancel_from_copy", Some(job.id));
            }
            Err(refusal) => report.alert(refusal.code(), Some(job.id)),
        }
        Ok(())
    }

    async fn fence(
        &self,
        _leader: &Leader,
        job: &OpenJob,
        report: &mut TickReport,
    ) -> Result<(), RunnerError> {
        match fence(&self.cp, job.id).await? {
            Ok(_) => report.fenced.push(job.id),
            // The window moved (a cancel is pending): not an incident.
            Err(Refusal::NotDue) => {}
            Err(Refusal::Held) => report.held.push(job.id),
            Err(refusal) => report.alert(refusal.code(), Some(job.id)),
        }
        Ok(())
    }

    async fn fenced(
        &self,
        _leader: &Leader,
        journal: &mut impl JournalSide,
        job: &OpenJob,
        report: &mut TickReport,
    ) -> Result<(), RunnerError> {
        let entries = registry_seqs(&self.cp, job).await?;
        // Physical deletion starts only once the copy holds the entries.
        if !registry_in_copy(&self.cp, &entries).await? {
            return Ok(());
        }
        if !cursor_passed(journal.cursor_registry_seq().await?, &entries) {
            return Ok(());
        }
        if job.fence_acked_at.is_none() {
            let at = self.clock.now().await?;
            record_ack(&self.cp, job.id, at).await?;
            report.acked.push(job.id);
        }
        self.advance(job, Advance::Purging, report).await
    }

    async fn purging(
        &self,
        job: &OpenJob,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<(), RunnerError> {
        for step in self.steps.iter().filter(|step| step.applies(job)) {
            match step.run(job).await {
                Ok(StepOutcome::Done) => {}
                Ok(StepOutcome::Pending) => return Ok(()),
                Err(error) => return self.fail(job, error.code, now, report).await,
            }
        }
        clear_failures(&self.cp, job.id).await?;
        self.advance(job, Advance::Verifying, report).await
    }

    async fn verifying(
        &self,
        job: &OpenJob,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<(), RunnerError> {
        match self.verifier.verify(job).await {
            Ok(Verdict::Proven(proof)) => {
                record_verification(&self.cp, job.id, &proof).await?;
                clear_failures(&self.cp, job.id).await?;
                self.advance(job, Advance::Deleted, report).await
            }
            Ok(Verdict::RowsFound(finding)) => {
                let again = last_verification(&self.cp, job.id)
                    .await?
                    .is_some_and(|stored| is_finding(&stored));
                // A second finding means the purge does not hold: page.
                let code = if again {
                    "deletion_verify_found_rows_again"
                } else {
                    "deletion_verify_found_rows"
                };
                report.alert(code, Some(job.id));
                record_verification(&self.cp, job.id, &finding).await?;
                self.advance(job, Advance::Purging, report).await
            }
            Ok(Verdict::Pending) => Ok(()),
            Err(error) => self.fail(job, error.code, now, report).await,
        }
    }

    async fn advance(
        &self,
        job: &OpenJob,
        to: Advance,
        report: &mut TickReport,
    ) -> Result<(), RunnerError> {
        match advance(&self.cp, job.id, to).await? {
            Ok(_) => report.advanced.push((job.id, to)),
            Err(refusal) => report.alert(refusal.code(), Some(job.id)),
        }
        Ok(())
    }

    async fn fail(
        &self,
        job: &OpenJob,
        code: &'static str,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<(), RunnerError> {
        record_failure(&self.cp, job.id, code, now).await?;
        // Out of attempts the stored failure time decides (retry::due).
        if job.attempts + 1 >= MAX_ATTEMPTS {
            self.lock_waits().remove(&job.id);
        } else {
            self.lock_waits().insert(job.id, now + RETRY_AFTER);
        }
        report.failed.push((job.id, code));
        Ok(())
    }

    /// Whether the job runs this cycle. A job out of attempts pages every
    /// cycle and, when its day is up, runs every cycle until a step fails
    /// again or it finishes; the try is reported once per stored failure.
    async fn due(
        &self,
        job: &OpenJob,
        now: DateTime<Utc>,
        report: &mut TickReport,
    ) -> Result<bool, RunnerError> {
        if job.attempts < MAX_ATTEMPTS {
            let short_wait = self.lock_waits().get(&job.id).copied();
            return Ok(retry::due(job.attempts, None, short_wait, now));
        }
        report.alert("deletion_job_attempts_exhausted", Some(job.id));
        let failed_at = last_failed_at(&self.cp, job.id).await?;
        if !retry::due(job.attempts, failed_at, None, now) {
            return Ok(false);
        }
        if self.lock_reported().first(job.id, failed_at) {
            report.exhausted_retries.push(ExhaustedRetry {
                job: job.id,
                kind: job.kind,
                attempts: job.attempts,
                last_failed_at: failed_at,
            });
        }
        Ok(true)
    }

    fn lock_reported(&self) -> std::sync::MutexGuard<'_, retry::Reported> {
        // A poisoned set only costs a repeated log line; its data stays usable.
        self.reported
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_waits(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, DateTime<Utc>>> {
        // A poisoned map only holds retry times; its data stays usable.
        self.retry_after
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
