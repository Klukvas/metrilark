//! The ClickHouse purge step of `deleting.purging` (ADR-0007 п. 13): it asks
//! the queue for its job's partitions and answers `Done` once nothing of the
//! job is left there. It only reads; the queue's cycle issues the mutations.
use super::keys::{self, Key, KeyWork};
use super::partitions::organization_projects;
use super::queue::{KeyTarget, MutationQueue, PurgeTarget};
use crate::deletion::steps::{Step, StepError, StepFuture, StepOutcome};
use metrilark_storage::deletion_runner::jobs::{JobKind, OpenJob};
use std::sync::Arc;

#[derive(Debug)]
pub struct ClickHousePurge {
    queue: Arc<MutationQueue>,
}

impl ClickHousePurge {
    pub fn new(queue: Arc<MutationQueue>) -> Self {
        Self { queue }
    }

    async fn run_job(&self, job: &OpenJob) -> Result<StepOutcome, StepError> {
        let acked_at = job.fence_acked_at.ok_or(StepError {
            code: "deletion_ch_not_acked",
        })?;
        let client = self.queue.client();
        if job.kind == JobKind::PropertyKeys {
            let project = job.project_id.ok_or(StepError {
                code: "deletion_ch_key_without_project",
            })?;
            let mut done = true;
            for name in &job.property_keys {
                let key = Key::resolve(client, project, name).await.map_err(code)?;
                done &= keys::work(client, &key).await.map_err(code)? == KeyWork::Done;
            }
            if done {
                return Ok(StepOutcome::Done);
            }
            self.queue.want_keys(KeyTarget {
                job: job.id,
                project,
                keys: job.property_keys.clone(),
                acked_at,
            });
            return Ok(StepOutcome::Pending);
        }
        let projects = match (job.kind, job.project_id) {
            (JobKind::Project, Some(project)) => vec![project],
            _ => organization_projects(client, job.organization_id)
                .await
                .map_err(code)?,
        };
        if self.queue.purged(&projects).await.map_err(code)? {
            return Ok(StepOutcome::Done);
        }
        self.queue.want(PurgeTarget {
            job: job.id,
            projects,
            acked_at,
        });
        Ok(StepOutcome::Pending)
    }
}

fn code(error: super::client::MaintError) -> StepError {
    StepError { code: error.code() }
}

impl Step for ClickHousePurge {
    fn name(&self) -> &'static str {
        "clickhouse_purge"
    }

    fn applies(&self, _job: &OpenJob) -> bool {
        true
    }

    fn run<'a>(&'a self, job: &'a OpenJob) -> StepFuture<'a, StepOutcome> {
        Box::pin(self.run_job(job))
    }
}
