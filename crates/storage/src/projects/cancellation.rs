//! The same cancellation protocol as tenancy: immutable cancelled copy before
//! COMMIT, rollback and bounded durable cancel_pending recovery on failure.
//! Tenancy's orchestration helpers are private; the copy protocol and S3 client
//! are reused through LifecycleCopy rather than introducing another transport.
use super::deletion::{current, lifecycle_error, timeout};
use super::{PgProjects, ProjectDeletionView, ProjectError, guard};
use crate::auth::transaction::Tx;
use crate::lifecycle_copy::{CopyEvent, LifecycleCopy, PUT_BUDGET};
use metrilark_control::authz::Rule;
use metrilark_identity::SessionDigest;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use uuid::Uuid;

const RECOVERY_BUDGET: Duration = Duration::from_secs(5);
const RECOVERY_DELAYS: [u64; 5] = [1, 2, 4, 8, 16];
static RECOVERY_WORKERS: Semaphore = Semaphore::const_new(32);

impl PgProjects {
    pub async fn cancel_project_deletion(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        copy: Arc<dyn LifecycleCopy>,
    ) -> Result<ProjectDeletionView, ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        timeout(&mut tx).await?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        super::project::view(&mut tx, org, project).await?;
        let view = current(&mut tx, org, project)
            .await?
            .ok_or(ProjectError::InvalidLifecycleState)?;
        auth.step_up(rule)?;
        let seq = sqlx::query!("/*cp:projects_deletion_cancel*/ SELECT public.lifecycle_cancel($1,$2) AS lifecycle_seq",view.deletion.job,auth.caller).fetch_one(&mut *tx).await.map_err(lifecycle_error)?.lifecycle_seq.ok_or(ProjectError::Unavailable)?;
        self.deletion_letters(&mut tx, org, project, true).await?;
        let row = sqlx::query!("/*cp:projects_deletion_event*/ SELECT target_kind,target_id,event,at FROM public.lifecycle_event WHERE lifecycle_seq=$1",seq).fetch_one(&mut *tx).await.map_err(ProjectError::db)?;
        let event = CopyEvent {
            lifecycle_seq: seq,
            deletion_job_id: Some(view.deletion.job),
            target_kind: row.target_kind,
            target_id: row.target_id,
            event: row.event,
            at: row.at,
        };
        let repository = self.clone();
        // An HTTP disconnect must not drop the PUT/COMMIT/recovery transaction.
        tokio::spawn(async move {
            repository
                .finish_cancel(tx, view, auth.caller, event, copy)
                .await
        })
        .await
        .map_err(|error| {
            let code = if error.is_panic() {
                "lifecycle_cancel_task_panicked"
            } else {
                "lifecycle_cancel_task_cancelled"
            };
            tracing::error!(target:"metrilark_storage::projects",code,"cancel task failed");
            ProjectError::CopyUnavailable
        })?
    }

    async fn finish_cancel(
        &self,
        tx: Tx<'static>,
        view: ProjectDeletionView,
        actor: Uuid,
        event: CopyEvent,
        copy: Arc<dyn LifecycleCopy>,
    ) -> Result<ProjectDeletionView, ProjectError> {
        let copied = tokio::spawn(async move {
            let key = event.key();
            match tokio::time::timeout(PUT_BUDGET,copy.put(&key,event.body())).await {
                Ok(Ok(())) => true,
                result => {
                    let code = match result { Ok(Err(error)) => error.code(), _ => "lifecycle_copy_outcome_unknown" };
                    tracing::warn!(target:"metrilark_storage::projects",code,"lifecycle copy write failed");
                    false
                }
            }
        }).await.unwrap_or(false);
        if copied {
            if tx.commit().await.map_err(ProjectError::db).is_ok() {
                return Ok(ProjectDeletionView {
                    deletion: crate::tenancy::DeletionView {
                        state: "active".into(),
                        cancel_pending_at: None,
                        ..view.deletion
                    },
                    ..view
                });
            }
            // A successful PUT survives an uncertain COMMIT for runner replay.
        } else if let Err(error) = tx.rollback().await {
            ProjectError::db(error);
        }
        if !self.try_cancel_recovery(view.deletion.job, actor, 1).await {
            self.spawn_cancel_recovery(view.deletion.job, actor);
        }
        Err(ProjectError::CopyUnavailable)
    }

    async fn try_cancel_recovery(&self, job: Uuid, actor: Uuid, attempt: usize) -> bool {
        match tokio::time::timeout(RECOVERY_BUDGET, self.cancel_failed(job, actor)).await {
            Ok(Ok(())) => true,
            Ok(Err(_)) => {
                tracing::warn!(target:"metrilark_storage::projects",code="lifecycle_cancel_pending_retry_failed",%job,attempt,"cancel recovery attempt failed");
                false
            }
            Err(_) => {
                tracing::warn!(target:"metrilark_storage::projects",code="lifecycle_cancel_pending_retry_timeout",%job,attempt,"cancel recovery attempt exceeded its deadline");
                false
            }
        }
    }

    fn spawn_cancel_recovery(&self, job: Uuid, actor: Uuid) {
        let permit = match RECOVERY_WORKERS.try_acquire() {
            Ok(permit) => permit,
            Err(_) => {
                tracing::error!(target:"metrilark_storage::projects",code="lifecycle_cancel_pending_worker_cap_reached",%job,"cancel recovery worker cap reached");
                return;
            }
        };
        let repository = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            for (index, seconds) in RECOVERY_DELAYS.into_iter().enumerate() {
                tokio::time::sleep(Duration::from_secs(seconds)).await;
                if repository.try_cancel_recovery(job, actor, index + 2).await {
                    return;
                }
            }
            tracing::error!(target:"metrilark_storage::projects",code="lifecycle_cancel_pending_failed",%job,"cancel recovery exhausted its attempts");
        });
    }

    async fn cancel_failed(&self, job: Uuid, actor: Uuid) -> Result<(), ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        timeout(&mut tx).await?;
        sqlx::query!(
            "/*cp:projects_deletion_recovery_timeout*/ SET LOCAL statement_timeout = '5s'"
        )
        .execute(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        sqlx::query!(
            "/*cp:projects_deletion_cancel_failed*/ SELECT public.lifecycle_cancel_failed($1,$2)",
            job,
            actor
        )
        .execute(&mut *tx)
        .await
        .map_err(lifecycle_error)?;
        tx.commit().await.map_err(ProjectError::db)
    }
}
