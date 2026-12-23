//! The check of `deleting.verifying` (ADR-0007 п. 12, 4-06 S18): ClickHouse,
//! the journal, the exports bucket and the control plane hold nothing of the
//! entity or the property key. It runs only after the job left the purge and
//! the builder finished a cycle started later (ADR-0006 §6), so it also
//! catches rows a build would bring back. Data found sends the job back to
//! purging; the proof goes to `deletion_job.verification`.
pub mod ch;
pub mod cp;
pub mod journal;
pub mod proof;
pub mod store;

use crate::deletion::ch::keys::Key;
use crate::deletion::ch::partitions::organization_projects;
use crate::deletion::ch::{MaintClient, MaintError};
use crate::deletion::journal::PurgeScope;
use crate::deletion::steps::{StepError, StepFuture, Verdict, Verifier};
use chrono::{DateTime, Utc};
use journal::JournalRows;
use metrilark_storage::deletion_runner::RunnerDbError;
use metrilark_storage::deletion_runner::jobs::{JobKind, OpenJob};
use metrilark_storage::deletion_runner::verify as cp_verify;
use metrilark_storage::export_store::{ExportObjects, ExportPrefix};
use proof::{Outcome, Proof};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use uuid::Uuid;

/// The start of the builder's last finished cycle, on ClickHouse's clock.
/// The worker records it after every cycle (S21).
#[derive(Debug, Default)]
pub struct BuilderCycles {
    last_started: Mutex<Option<DateTime<Utc>>>,
}

impl BuilderCycles {
    pub fn finished(&self, started_at: DateTime<Utc>) {
        let mut last = self
            .last_started
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if last.is_none_or(|known| known < started_at) {
            *last = Some(started_at);
        }
    }

    fn started_after(&self, at: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let last = self
            .last_started
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        last.filter(|started| *started > at)
    }
}

pub struct Verification {
    cp: sqlx::PgPool,
    ch: MaintClient,
    journal: Box<dyn JournalRows>,
    exports: Arc<dyn ExportObjects>,
    cycles: Arc<BuilderCycles>,
    /// When this process first saw each job in verifying; a restart waits
    /// for one more cycle.
    entered: Mutex<HashMap<Uuid, DateTime<Utc>>>,
}

impl std::fmt::Debug for Verification {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Verification").finish_non_exhaustive()
    }
}

impl Verification {
    pub fn new(
        cp: sqlx::PgPool,
        ch: MaintClient,
        journal: Box<dyn JournalRows>,
        exports: Arc<dyn ExportObjects>,
        cycles: Arc<BuilderCycles>,
    ) -> Self {
        Self {
            cp,
            ch,
            journal,
            exports,
            cycles,
            entered: Mutex::new(HashMap::new()),
        }
    }

    async fn check(&self, job: &OpenJob) -> Result<Verdict, StepError> {
        let now = self.ch.now().await.map_err(maint)?;
        let entered = *self.entered().entry(job.id).or_insert(now);
        let Some(cycle) = self.cycles.started_after(entered) else {
            return Ok(Verdict::Pending);
        };
        let proof = match job.kind {
            JobKind::PropertyKeys => self.key_proof(job, now, cycle).await?,
            JobKind::Project | JobKind::Organization => {
                match self.entity_proof(job, now, cycle).await? {
                    Some(proof) => proof,
                    None => return Ok(Verdict::Pending),
                }
            }
        };
        let verdict = match proof.outcome() {
            Outcome::Pending => return Ok(Verdict::Pending),
            Outcome::Proven => Verdict::Proven(proof.to_json(&[])),
            Outcome::Found(found) => Verdict::RowsFound(proof.to_json(&found)),
        };
        self.entered().remove(&job.id);
        Ok(verdict)
    }

    /// `None` while the journal's cleanup key is busy.
    async fn entity_proof(
        &self,
        job: &OpenJob,
        now: DateTime<Utc>,
        cycle: DateTime<Utc>,
    ) -> Result<Option<Proof>, StepError> {
        let organization = job.organization_id;
        let (projects, prefix, scope_project) = match (job.kind, job.project_id) {
            (JobKind::Project, Some(project)) => (
                vec![project],
                ExportPrefix::project(organization, project),
                Some(project),
            ),
            (JobKind::Organization, None) => (
                self.organization_projects(organization).await?,
                ExportPrefix::organization(organization),
                None,
            ),
            _ => return Err(UNEXPECTED_JOB),
        };
        let environments = cp_verify::environments(&self.cp, &projects)
            .await
            .map_err(db)?;
        let scope = match scope_project {
            Some(project) => PurgeScope::project(organization, project, environments),
            None => PurgeScope::organization(organization, environments),
        };
        let Some(journal_rows) = self.journal.remaining(&scope).await? else {
            return Ok(None);
        };
        let clickhouse_rows = ch::project_rows(&self.ch, &projects).await.map_err(maint)?;
        let mutations = self.mutations(job, &projects).await?;
        let parts = ch::stale_parts(&self.ch, &mutations).await.map_err(maint)?;
        let objects = store::objects(self.exports.as_ref(), &[prefix])
            .await
            .map_err(|error| StepError { code: error.code() })?;
        let organization_tables = (job.kind == JobKind::Organization).then_some(organization);
        let cp_rows = cp::entity_rows(&self.cp, job.id, &projects, organization_tables)
            .await
            .map_err(db)?;
        Ok(Some(Proof {
            kind: job.kind.as_str(),
            checked_at: now,
            builder_cycle_at: cycle,
            clickhouse_rows,
            mutations,
            parts,
            journal_rows: Some(journal_rows),
            export_objects: Some(objects),
            export_keys: None,
            export_key_filters: None,
            control_plane_checked: cp_rows.checked,
            control_plane_with_rows: cp_rows.with_rows,
        }))
    }

    async fn key_proof(
        &self,
        job: &OpenJob,
        now: DateTime<Utc>,
        cycle: DateTime<Utc>,
    ) -> Result<Proof, StepError> {
        let project = job.project_id.ok_or(UNEXPECTED_JOB)?;
        let mut clickhouse_rows = BTreeMap::new();
        for name in &job.property_keys {
            let key = Key::resolve(&self.ch, project, name).await.map_err(maint)?;
            for (table, rows) in ch::key_rows(&self.ch, &key).await.map_err(maint)? {
                *clickhouse_rows.entry(table).or_insert(0) += rows;
            }
        }
        let mutations = self.mutations(job, &[project]).await?;
        let parts = ch::stale_parts(&self.ch, &mutations).await.map_err(maint)?;
        let evidence = cp_verify::key_evidence(&self.cp, job.id, project)
            .await
            .map_err(db)?;
        let exports = cp_verify::project_exports(&self.cp, project)
            .await
            .map_err(db)?;
        Ok(Proof {
            kind: job.kind.as_str(),
            checked_at: now,
            builder_cycle_at: cycle,
            clickhouse_rows,
            mutations,
            parts,
            journal_rows: None,
            export_objects: Some(
                store::key_objects(
                    self.exports.as_ref(),
                    job.organization_id,
                    project,
                    &exports,
                    &evidence,
                )
                .await
                .map_err(|error| StepError { code: error.code() })?,
            ),
            export_keys: Some(evidence.keys_left),
            export_key_filters: Some(store::key_filters(&exports, &job.property_keys)),
            control_plane_checked: Vec::new(),
            control_plane_with_rows: Vec::new(),
        })
    }

    /// The control plane's projects and those ClickHouse still holds rows
    /// of, orphans included (ADR-0007 п. 8).
    async fn organization_projects(&self, organization: Uuid) -> Result<Vec<Uuid>, StepError> {
        let mut projects: BTreeSet<Uuid> = cp_verify::organization_projects(&self.cp, organization)
            .await
            .map_err(db)?
            .into_iter()
            .collect();
        projects.extend(
            organization_projects(&self.ch, organization)
                .await
                .map_err(maint)?,
        );
        Ok(projects.into_iter().collect())
    }

    async fn mutations(
        &self,
        job: &OpenJob,
        projects: &[Uuid],
    ) -> Result<Vec<ch::JobMutation>, StepError> {
        let since = job.fence_acked_at.ok_or(StepError {
            code: "deletion_verify_not_acked",
        })?;
        ch::job_mutations(&self.ch, since, projects)
            .await
            .map_err(maint)
    }

    fn entered(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, DateTime<Utc>>> {
        // A poisoned map only holds entry moments; its data stays usable.
        self.entered.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

const UNEXPECTED_JOB: StepError = StepError {
    code: "deletion_verify_unexpected_job",
};

fn maint(error: MaintError) -> StepError {
    StepError { code: error.code() }
}

fn db(error: RunnerDbError) -> StepError {
    StepError { code: error.code() }
}

impl Verifier for Verification {
    fn verify<'a>(&'a self, job: &'a OpenJob) -> StepFuture<'a, Verdict> {
        Box::pin(self.check(job))
    }
}
