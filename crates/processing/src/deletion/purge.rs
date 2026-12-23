//! `exports_purge` and `control_plane_purge` of a project or organization
//! job (ADR-0007 п. 9, п. 12; 4-06 S19). The SQL lives with the runner's role
//! in `metrilark_storage::deletion_runner`; here they become steps.
//! A key job also removes late objects and redacts residual filters.
//! The request transaction already shredded its export keys.
use crate::deletion::steps::{Step, StepError, StepFuture, StepOutcome};
use metrilark_storage::deletion_runner::RunnerDbError;
use metrilark_storage::deletion_runner::cp_purge::{CpPurge, purge};
use metrilark_storage::deletion_runner::exports_purge::{Shred, entity, shred_keys};
use metrilark_storage::deletion_runner::jobs::{JobKind, JobState, OpenJob, held, holds};
use metrilark_storage::deletion_runner::verify::key_evidence;
use metrilark_storage::export_store::{
    ExportObjectKey, ExportObjects, ExportPrefix, ExportStoreError,
};
use std::sync::Arc;

fn database(error: RunnerDbError) -> StepError {
    StepError { code: error.code() }
}

fn store(error: ExportStoreError) -> StepError {
    StepError { code: error.code() }
}

#[derive(Debug)]
pub struct ExportsPurge {
    cp: sqlx::PgPool,
    objects: Arc<dyn ExportObjects>,
}

impl ExportsPurge {
    pub fn new(cp: sqlx::PgPool, objects: Arc<dyn ExportObjects>) -> Self {
        Self { cp, objects }
    }

    // A late PUT can finish after the janitor has cleared object_key.
    // Reconcile only the canonical paths in the fenced set. A finding
    // during verification is never cleaned up by verification itself.
    async fn purge_key_objects(&self, job: &OpenJob) -> Result<StepOutcome, StepError> {
        if job.state != JobState::Purging || held(job, &holds(&self.cp).await.map_err(database)?) {
            return Ok(StepOutcome::Pending);
        }
        let project = job
            .project_id
            .ok_or_else(|| database(RunnerDbError::UnknownValue))?;
        let evidence = key_evidence(&self.cp, job.id, project)
            .await
            .map_err(database)?;
        if evidence.keys_left != 0 {
            return Err(StepError {
                code: "export_key_not_shredded",
            });
        }
        if evidence.affected.is_empty() {
            return Ok(StepOutcome::Done);
        }
        let prefix = ExportPrefix::project(job.organization_id, project);
        let mut keys = std::collections::BTreeMap::new();
        for id in evidence.affected {
            let key = ExportObjectKey::new(job.organization_id, project, id);
            keys.insert(key.as_str().to_owned(), key);
        }
        for item in self.objects.list(&prefix).await.map_err(store)? {
            if let Some(key) = keys.get(&item.key) {
                self.objects.delete(key).await.map_err(store)?;
            }
        }
        let left = self.objects.list(&prefix).await.map_err(store)?;
        if left.iter().any(|item| keys.contains_key(&item.key)) {
            return Ok(StepOutcome::Pending);
        }
        Ok(StepOutcome::Done)
    }

    /// Keys first: an object uploaded after the listing below is already
    /// unreadable, and the next cycle (or the nightly job) removes it.
    async fn run_job(&self, job: &OpenJob) -> Result<StepOutcome, StepError> {
        if job.kind == JobKind::PropertyKeys {
            return self.purge_key_objects(job).await;
        }
        if shred_keys(&self.cp, job).await.map_err(database)? == Shred::Held {
            return Ok(StepOutcome::Pending);
        }
        let prefix = match entity(job).map_err(database)? {
            (organization, Some(project)) => ExportPrefix::project(organization, project),
            (organization, None) => ExportPrefix::organization(organization),
        };
        self.objects.delete_prefix(&prefix).await.map_err(store)?;
        if self.objects.list(&prefix).await.map_err(store)?.is_empty() {
            Ok(StepOutcome::Done)
        } else {
            Ok(StepOutcome::Pending)
        }
    }
}

impl Step for ExportsPurge {
    fn name(&self) -> &'static str {
        "exports_purge"
    }

    fn applies(&self, _job: &OpenJob) -> bool {
        true
    }

    fn run<'a>(&'a self, job: &'a OpenJob) -> StepFuture<'a, StepOutcome> {
        Box::pin(self.run_job(job))
    }
}

#[derive(Debug)]
pub struct ControlPlanePurge {
    cp: sqlx::PgPool,
}

impl ControlPlanePurge {
    pub fn new(cp: sqlx::PgPool) -> Self {
        Self { cp }
    }

    async fn run_job(&self, job: &OpenJob) -> Result<StepOutcome, StepError> {
        match purge(&self.cp, job).await.map_err(database)? {
            CpPurge::Done => Ok(StepOutcome::Done),
            CpPurge::Held | CpPurge::InvitationsReferenced => Ok(StepOutcome::Pending),
        }
    }
}

impl Step for ControlPlanePurge {
    fn name(&self) -> &'static str {
        "control_plane_purge"
    }

    fn applies(&self, _job: &OpenJob) -> bool {
        true
    }

    fn run<'a>(&'a self, job: &'a OpenJob) -> StepFuture<'a, StepOutcome> {
        Box::pin(self.run_job(job))
    }
}
