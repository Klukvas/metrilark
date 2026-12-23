//! The export job as background work of the API (4-06 S11b): one job per
//! slot of [`SLOT_LOCKS`], each a pass every [`POLL`] that drains the queue.
//! Nothing is written to the `exports` bucket before its check passed: a
//! versioned bucket stops the start, an unreachable one holds the jobs until
//! a pass can check it (ADR-0007 п. 9).
use super::job::{FileWork, OPERATION, ReportSource, report};
use metrilark_server::service;
use metrilark_storage::export::{PgExportJobs, SLOT_LOCKS, SlotRun};
use metrilark_storage::export_store::{ExportStoreError, S3ExportStore};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How often an idle slot looks at the queue.
const POLL: Duration = Duration::from_secs(2);
/// The start waits this long for the bucket check, then leaves it to the jobs.
const START_CHECK: Duration = Duration::from_secs(10);

/// The slots of this process and what they share.
#[derive(Debug)]
pub struct ExportRunner {
    jobs: PgExportJobs,
    work: FileWork,
    bucket: S3ExportStore,
    bucket_checked: AtomicBool,
    /// One warning per process for a check that could not run, not one a pass.
    deferral_logged: AtomicBool,
}

impl ExportRunner {
    pub fn new(jobs: PgExportJobs, source: Arc<dyn ReportSource>, bucket: S3ExportStore) -> Self {
        Self {
            jobs,
            work: FileWork::new(source, Arc::new(bucket.clone())),
            bucket,
            bucket_checked: AtomicBool::new(false),
            deferral_logged: AtomicBool::new(false),
        }
    }

    /// The start-up check: a versioned bucket refuses the start.
    pub async fn check_at_start(&self) -> Result<(), &'static str> {
        match tokio::time::timeout(START_CHECK, self.bucket.check_bucket()).await {
            Ok(Ok(())) => self.bucket_checked.store(true, Ordering::Release),
            Ok(Err(ExportStoreError::BucketVersioned)) => return Err("exports_bucket_versioned"),
            Ok(Err(error)) => self.defer(error.code()),
            Err(_) => self.defer(ExportStoreError::Timeout.code()),
        }
        Ok(())
    }

    async fn bucket_ready(&self) -> bool {
        if self.bucket_checked.load(Ordering::Acquire) {
            return true;
        }
        match self.bucket.check_bucket().await {
            Ok(()) => {
                self.bucket_checked.store(true, Ordering::Release);
                true
            }
            Err(error) => {
                self.defer(error.code());
                false
            }
        }
    }

    fn defer(&self, cause: &'static str) {
        if !self.deferral_logged.swap(true, Ordering::AcqRel) {
            tracing::warn!(target: "metrilark_api::exports", code = "export_bucket_unchecked", error = cause, "export jobs wait for the bucket check");
        }
    }

    /// One pass of slot `index`: the orphan sweep on the first slot, then
    /// jobs until the queue is empty or the slot is busy.
    async fn pass(&self, index: usize) {
        if !self.bucket_ready().await {
            return;
        }
        let Ok(rule) = crate::authz::rule(OPERATION) else {
            tracing::error!(target: "metrilark_api::exports", code = "export_job_rule_missing", "export job pass failed");
            return;
        };
        if index == 0 {
            match self.jobs.fail_orphans(None, &self.work).await {
                Ok(0) => {}
                Ok(failed) => {
                    tracing::warn!(target: "metrilark_api::exports", code = "export_orphans_failed", failed, "export jobs left running were failed");
                }
                Err(_) => {
                    tracing::warn!(target: "metrilark_api::exports", code = "export_job_pass_failed", "export job pass failed");
                }
            }
        }
        loop {
            let outcome = self.jobs.run_slot(index, rule, None, &self.work).await;
            report(&outcome);
            if !matches!(
                outcome,
                Ok(SlotRun::Ready { .. } | SlotRun::Failed { .. } | SlotRun::Gone { .. })
            ) {
                return;
            }
        }
    }
}

/// One background job per slot. Shutdown drops a pass in flight: its slot
/// lock goes with the connection and the job left `running` is failed by
/// the next sweep of any instance.
pub fn jobs(runner: &Arc<ExportRunner>) -> Vec<service::Job> {
    (0..SLOT_LOCKS.len())
        .map(|index| {
            let runner = runner.clone();
            let job: service::Job = Box::new(move |shutdown| {
                Box::pin(async move {
                    crate::every_until_shutdown(shutdown, POLL, || runner.pass(index)).await;
                    Ok(())
                })
            });
            job
        })
        .collect()
}
