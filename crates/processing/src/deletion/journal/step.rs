//! `journal_purge` as the runner's first purge step (4-06 S21). The scope is
//! read with the runner's role before `control_plane_purge` removes the
//! environments; the purge itself runs on a `journal_maint` session.
use super::{PurgeError, PurgeOutcome, PurgeScope, journal_purge};
use crate::deletion::steps::{Step, StepError, StepFuture, StepOutcome};
use metrilark_storage::deletion_runner::RunnerDbError;
use metrilark_storage::deletion_runner::exports_purge::entity;
use metrilark_storage::deletion_runner::jobs::{JobKind, OpenJob};
use metrilark_storage::deletion_runner::verify as cp_verify;
use sqlx::PgPool;

const JOURNAL_FAILED: StepError = StepError {
    code: "deletion_journal_purge",
};

fn database(error: RunnerDbError) -> StepError {
    StepError { code: error.code() }
}

#[derive(Debug, Clone)]
pub struct JournalPurge {
    /// The `cp_deletion_runner` pool: projects and environments of the job.
    cp: PgPool,
    /// The `journal_maint` pool.
    journal: PgPool,
}

impl JournalPurge {
    pub fn new(cp: PgPool, journal: PgPool) -> Self {
        Self { cp, journal }
    }

    async fn scope(&self, job: &OpenJob) -> Result<PurgeScope, StepError> {
        let (organization, project) = entity(job).map_err(database)?;
        let projects = match project {
            Some(project) => vec![project],
            None => cp_verify::organization_projects(&self.cp, organization)
                .await
                .map_err(database)?,
        };
        let environments = cp_verify::environments(&self.cp, &projects)
            .await
            .map_err(database)?;
        Ok(match project {
            Some(project) => PurgeScope::project(organization, project, environments),
            None => PurgeScope::organization(organization, environments),
        })
    }

    async fn run_job(&self, job: &OpenJob) -> Result<StepOutcome, StepError> {
        let scope = self.scope(job).await?;
        let mut conn = self.journal.acquire().await.map_err(|_| JOURNAL_FAILED)?;
        match journal_purge(&mut conn, &scope).await {
            Ok(PurgeOutcome::Purged(_)) => Ok(StepOutcome::Done),
            // Busy key, a refused batch (paused, above the bound) or rows a
            // recount still sees: the next cycle continues where this stopped.
            Ok(
                PurgeOutcome::Busy | PurgeOutcome::Waiting { .. } | PurgeOutcome::Remaining { .. },
            ) => Ok(StepOutcome::Pending),
            Err(PurgeError::Aborted { .. }) => {
                // The session failed its ROLLBACK: it never goes back to the pool.
                drop(conn.detach());
                Err(JOURNAL_FAILED)
            }
            Err(PurgeError::Sql { .. }) => Err(JOURNAL_FAILED),
        }
    }
}

impl Step for JournalPurge {
    fn name(&self) -> &'static str {
        "journal_purge"
    }

    /// A key job has no journal rows of its own to remove (ADR-0007 п. 7).
    fn applies(&self, job: &OpenJob) -> bool {
        job.kind != JobKind::PropertyKeys
    }

    fn run<'a>(&'a self, job: &'a OpenJob) -> StepFuture<'a, StepOutcome> {
        Box::pin(self.run_job(job))
    }
}
