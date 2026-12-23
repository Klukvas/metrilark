//! `metrilark maintenance pause|resume all|deletion_runner` (4-07 S10).
//!
//! The pause is a `maintenance_pause` row: the deletion runner, retention,
//! the day builder and quarantine reprocess stop at their next check.
//! Removing the row is step 16 of ADR-0008 п. 14. A repeat changes nothing
//! and is audited with `changed = false`.

use super::FailoverError;
use serde_json::json;
use sqlx::PgPool;

/// The jobs an operator pauses by hand; the rest belong to their owners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenanceJob {
    All,
    DeletionRunner,
}

impl MaintenanceJob {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "all" => Some(Self::All),
            "deletion_runner" => Some(Self::DeletionRunner),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::DeletionRunner => "deletion_runner",
        }
    }
}

/// Inserts the pause row unless it exists. `true` when this call paused.
pub(super) async fn pause(
    pool: &PgPool,
    job: MaintenanceJob,
    reason: &str,
) -> Result<bool, FailoverError> {
    pause_job(pool, job.as_str(), reason).await
}

/// Any job of the `maintenance_pause` CHECK: the restore's own rows (step 1)
/// come through here, the operator's only through [`MaintenanceJob`].
pub(super) async fn pause_job(
    pool: &PgPool,
    job: &str,
    reason: &str,
) -> Result<bool, FailoverError> {
    let mut tx = pool.begin().await?;
    let changed = pause_in(&mut tx, job, reason).await?;
    tx.commit().await?;
    Ok(changed)
}

pub(super) async fn pause_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &str,
    reason: &str,
) -> Result<bool, FailoverError> {
    let changed = sqlx::query!(
        "/*cp:failover_maintenance_pause*/ INSERT INTO public.maintenance_pause (job,reason) VALUES ($1,$2) ON CONFLICT (job) DO NOTHING",
        job,
        reason
    )
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1;
    let details = json!({"job": job, "changed": changed});
    sqlx::query!(
        "/*cp:failover_maintenance_pause_audit*/ INSERT INTO public.operator_event (actor_kind,target_type,action,details) VALUES ('operator','system','maintenance.pause',$1)",
        details
    )
    .execute(&mut **tx)
    .await?;
    Ok(changed)
}

/// Deletes the pause row. `true` when this call resumed the job.
pub(super) async fn resume(pool: &PgPool, job: MaintenanceJob) -> Result<bool, FailoverError> {
    resume_job(pool, job.as_str()).await
}

/// Deletes any job's row; see [`pause_job`].
pub(super) async fn resume_job(pool: &PgPool, job: &str) -> Result<bool, FailoverError> {
    let mut tx = pool.begin().await?;
    let changed = resume_in(&mut tx, job).await?;
    tx.commit().await?;
    Ok(changed)
}

pub(super) async fn resume_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &str,
) -> Result<bool, FailoverError> {
    let changed = sqlx::query!(
        "/*cp:failover_maintenance_resume*/ DELETE FROM public.maintenance_pause WHERE job=$1",
        job
    )
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1;
    let details = json!({"job": job, "changed": changed});
    sqlx::query!(
        "/*cp:failover_maintenance_resume_audit*/ INSERT INTO public.operator_event (actor_kind,target_type,action,details) VALUES ('operator','system','maintenance.resume',$1)",
        details
    )
    .execute(&mut **tx)
    .await?;
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::MaintenanceJob;

    #[test]
    fn only_all_and_deletion_runner_are_operator_jobs() {
        for job in [MaintenanceJob::All, MaintenanceJob::DeletionRunner] {
            assert_eq!(MaintenanceJob::parse(job.as_str()), Some(job));
        }
        for other in [
            "retention",
            "reports",
            "billing_timers",
            "billing_write",
            "ALL",
            "",
        ] {
            assert_eq!(MaintenanceJob::parse(other), None, "{other}");
        }
    }
}
