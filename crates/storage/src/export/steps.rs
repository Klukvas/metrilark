//! The transitions of one export job on a slot's connection (4-06 S11): the
//! claim from the fair queue, the check before the PUT and `ready`. Each
//! repeats the requester's admission; a refusal fails the row in the same
//! transaction.
use super::job::{Claim, FailCode, Liveness, Published, ReadyFile, RunningExport};
use super::queue::{QueueHead, next_head};
use crate::auth::transaction::Tx;
use crate::export_store::ExportObjectKey;
use crate::projects::{ProjectError, guard};
use chrono::{DateTime, Utc};
use metrilark_control::authz::Rule;
use sqlx::Connection;
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

const CLAIM_LOCK: &str = "export_job_claim";

/// A held slot: its connection owns the session lock, released when the slot
/// is dropped on any return, error or cancellation.
pub(super) struct ExportSlot<C> {
    pub(super) connection: C,
}

impl<C> std::fmt::Debug for ExportSlot<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportSlot").finish_non_exhaustive()
    }
}

impl<C: Connection<Database = sqlx::Postgres>> ExportSlot<C> {
    /// Moves the next job of the fair queue to `running` with its object key
    /// (written before the PUT, so a purge or the janitor finds the object).
    /// `scope` limits the queue to some organizations (live tests share
    /// their database with other suites); production passes `None`.
    pub(super) async fn claim(
        &mut self,
        rule: &Rule,
        scope: Option<&BTreeSet<Uuid>>,
    ) -> Result<Claim, ProjectError> {
        let mut tx = self.connection.begin().await.map_err(ProjectError::db)?;
        sqlx::query!(
            "/*cp:export_job_claim_lock*/ SELECT pg_advisory_xact_lock(hashtextextended($1,10404))",
            CLAIM_LOCK
        )
        .execute(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        let in_scope = |organization: &Uuid| scope.is_none_or(|orgs| orgs.contains(organization));
        let heads: Vec<QueueHead> = sqlx::query!("/*cp:export_job_queue_heads*/ SELECT DISTINCT ON (organization_id) id,organization_id,project_id,requested_by,created_at FROM public.export WHERE state='queued' ORDER BY organization_id,created_at,id")
            .fetch_all(&mut *tx)
            .await
            .map_err(ProjectError::db)?
            .into_iter()
            .filter(|row| in_scope(&row.organization_id))
            .map(|row| QueueHead {
                id: row.id,
                organization_id: row.organization_id,
                project_id: row.project_id,
                requested_by: row.requested_by,
                created_at: row.created_at,
            })
            .collect();
        if heads.is_empty() {
            tx.commit().await.map_err(ProjectError::db)?;
            return Ok(Claim::Idle);
        }
        let mut running: HashMap<Uuid, usize> = HashMap::new();
        for row in sqlx::query!(
            "/*cp:export_job_running_orgs*/ SELECT organization_id FROM public.export WHERE state='running'"
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(ProjectError::db)?
        {
            *running.entry(row.organization_id).or_default() += 1;
        }
        let organizations: Vec<Uuid> = heads.iter().map(|head| head.organization_id).collect();
        let finished: HashMap<Uuid, DateTime<Utc>> = sqlx::query!("/*cp:export_job_last_finished*/ SELECT DISTINCT ON (organization_id) organization_id,finished_at FROM public.export WHERE organization_id=ANY($1) AND finished_at IS NOT NULL ORDER BY organization_id,finished_at DESC", &organizations)
            .fetch_all(&mut *tx)
            .await
            .map_err(ProjectError::db)?
            .into_iter()
            .filter_map(|row| row.finished_at.map(|at| (row.organization_id, at)))
            .collect();
        let Some(head) = next_head(&heads, &running, &finished).cloned() else {
            tx.commit().await.map_err(ProjectError::db)?;
            return Ok(Claim::Idle);
        };
        if let Some(code) = refusal(
            &mut tx,
            rule,
            head.organization_id,
            head.project_id,
            head.requested_by,
        )
        .await?
        {
            fail_in(&mut tx, head.id, code).await?;
            tx.commit().await.map_err(ProjectError::db)?;
            return Ok(Claim::Refused { id: head.id, code });
        }
        let key = ExportObjectKey::new(head.organization_id, head.project_id, head.id);
        let row = sqlx::query!("/*cp:export_job_claim*/ UPDATE public.export SET state='running',object_key=$2 WHERE id=$1 AND state='queued' RETURNING generation,request", head.id, key.as_str())
            .fetch_optional(&mut *tx)
            .await
            .map_err(ProjectError::db)?;
        tx.commit().await.map_err(ProjectError::db)?;
        // The claim lock makes a lost row impossible here; if it ever is, the
        // next pass picks again.
        Ok(row.map_or(Claim::Idle, |row| {
            Claim::Running(RunningExport {
                id: head.id,
                organization_id: head.organization_id,
                project_id: head.project_id,
                requested_by: head.requested_by,
                generation: row.generation,
                request: row.request,
                created_at: head.created_at,
            })
        }))
    }

    /// The check before the PUT: the row is still `running` and its requester
    /// and project still admit it (a refusal fails the row here).
    pub(super) async fn check(
        &mut self,
        rule: &Rule,
        job: &RunningExport,
    ) -> Result<Liveness, ProjectError> {
        let mut tx = self.connection.begin().await.map_err(ProjectError::db)?;
        let state = sqlx::query!(
            "/*cp:export_job_state*/ SELECT state FROM public.export WHERE id=$1",
            job.id
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(ProjectError::db)?
        .map(|row| row.state);
        if state.as_deref() != Some("running") {
            tx.commit().await.map_err(ProjectError::db)?;
            return Ok(Liveness::Gone);
        }
        let liveness = match refusal(
            &mut tx,
            rule,
            job.organization_id,
            job.project_id,
            job.requested_by,
        )
        .await?
        {
            Some(code) => {
                fail_in(&mut tx, job.id, code).await?;
                Liveness::Refused(code)
            }
            None => Liveness::Running,
        };
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(liveness)
    }

    /// After the PUT, in one transaction: the row locked and still `running`,
    /// the admission again, then `ready` with the key, both sizes and
    /// `expires_at = finished_at + 7 days`.
    pub(super) async fn publish(
        &mut self,
        rule: &Rule,
        job: &RunningExport,
        file: ReadyFile,
    ) -> Result<Published, ProjectError> {
        let plaintext_size =
            i64::try_from(file.plaintext_size).map_err(|_| ProjectError::Unavailable)?;
        let size_bytes = i64::try_from(file.size_bytes).map_err(|_| ProjectError::Unavailable)?;
        let mut tx = self.connection.begin().await.map_err(ProjectError::db)?;
        let state = sqlx::query!(
            "/*cp:export_job_lock*/ SELECT state FROM public.export WHERE id=$1 FOR UPDATE",
            job.id
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(ProjectError::db)?
        .map(|row| row.state);
        if state.as_deref() != Some("running") {
            tx.commit().await.map_err(ProjectError::db)?;
            return Ok(Published::Gone);
        }
        if let Some(code) = refusal(
            &mut tx,
            rule,
            job.organization_id,
            job.project_id,
            job.requested_by,
        )
        .await?
        {
            fail_in(&mut tx, job.id, code).await?;
            tx.commit().await.map_err(ProjectError::db)?;
            return Ok(Published::Refused(code));
        }
        let row = sqlx::query!("/*cp:export_job_ready*/ UPDATE public.export SET state='ready',enc_identity=$2,plaintext_size=$3,size_bytes=$4,finished_at=now(),expires_at=now()+interval '7 days' WHERE id=$1 AND state='running' RETURNING finished_at,expires_at", job.id, file.identity.as_slice(), plaintext_size, size_bytes)
            .fetch_optional(&mut *tx)
            .await
            .map_err(ProjectError::db)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(match row {
            Some(row) => Published::Ready {
                finished_at: row.finished_at.ok_or(ProjectError::Unavailable)?,
                expires_at: row.expires_at.ok_or(ProjectError::Unavailable)?,
            },
            None => Published::Gone,
        })
    }

    /// Every `running` job, oldest first: the orphans once every slot lock
    /// is held by the sweep.
    pub(super) async fn orphans(&mut self) -> Result<Vec<RunningExport>, ProjectError> {
        let mut tx = self.connection.begin().await.map_err(ProjectError::db)?;
        let rows = sqlx::query!("/*cp:export_job_orphans*/ SELECT id,organization_id,project_id,requested_by,generation,request,created_at FROM public.export WHERE state='running' ORDER BY created_at,id")
            .fetch_all(&mut *tx)
            .await
            .map_err(ProjectError::db)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(rows
            .into_iter()
            .map(|row| RunningExport {
                id: row.id,
                organization_id: row.organization_id,
                project_id: row.project_id,
                requested_by: row.requested_by,
                generation: row.generation,
                request: row.request,
                created_at: row.created_at,
            })
            .collect())
    }

    /// `running` (or a still `queued`) job to `failed`; false when the row
    /// had already left both.
    pub(super) async fn fail(&mut self, id: Uuid, code: FailCode) -> Result<bool, ProjectError> {
        let mut tx = self.connection.begin().await.map_err(ProjectError::db)?;
        let failed = fail_in(&mut tx, id, code).await?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(failed)
    }

    /// The object of a failed job is deleted: the janitor has nothing left to
    /// remove.
    pub(super) async fn object_deleted(&mut self, id: Uuid) -> Result<(), ProjectError> {
        let mut tx = self.connection.begin().await.map_err(ProjectError::db)?;
        sqlx::query!(
            "/*cp:export_job_object_deleted*/ UPDATE public.export SET object_key=NULL WHERE id=$1 AND state='failed'",
            id
        )
        .execute(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        tx.commit().await.map_err(ProjectError::db)
    }
}

/// The requester's admission under `rule` and the project's state, as the
/// request that queued the job passed them; `None` admits.
async fn refusal(
    tx: &mut Tx<'_>,
    rule: &Rule,
    organization: Uuid,
    project: Uuid,
    requester: Uuid,
) -> Result<Option<FailCode>, ProjectError> {
    let admitted = match guard::admit_member(tx, rule, organization, requester).await {
        Ok(()) => guard::project_read(tx, organization, project)
            .await
            .map(drop),
        Err(error) => Err(error),
    };
    match admitted {
        Ok(()) => Ok(None),
        Err(ProjectError::Unavailable) => Err(ProjectError::Unavailable),
        Err(ProjectError::Unauthorized) => Ok(Some(FailCode::AccountDeleted)),
        Err(_) => Ok(Some(FailCode::EntityDeleted)),
    }
}

async fn fail_in(tx: &mut Tx<'_>, id: Uuid, code: FailCode) -> Result<bool, ProjectError> {
    let done = sqlx::query!("/*cp:export_job_fail*/ UPDATE public.export SET state='failed',error_code=$2,finished_at=now() WHERE id=$1 AND state IN ('queued','running')", id, code.as_str())
        .execute(&mut **tx)
        .await
        .map_err(ProjectError::db)?;
    Ok(done.rows_affected() == 1)
}
