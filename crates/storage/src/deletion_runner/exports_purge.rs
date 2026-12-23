//! `exports_purge` of a project or organization job (ADR-0007 п. 9, 4-06
//! S19): the keys go first, in one transaction, so an object that lands in
//! the bucket after the listing is already unreadable; the objects of the
//! entity's prefix go after it (the S8 store). A `ready` export expires now
//! (`expires_at = now()`, from which the nightly job counts a keyless
//! object's age), a `queued`/`running` one fails as `entity_deleted`.
//! An unconfirmed registry hold stops it before any write.
use super::RunnerDbError;
use super::jobs::{JobKind, OpenJob, held, holds};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shred {
    /// A hold covers the job: nothing was written.
    Held,
    /// Every export of the entity is keyless.
    Done { expired: u64, failed: u64 },
}

/// The entity of a project or organization job: its organization, and its
/// project for a project job.
pub fn entity(job: &OpenJob) -> Result<(uuid::Uuid, Option<uuid::Uuid>), RunnerDbError> {
    match (job.kind, job.project_id) {
        (JobKind::Project, Some(project)) => Ok((job.organization_id, Some(project))),
        (JobKind::Organization, None) => Ok((job.organization_id, None)),
        _ => Err(RunnerDbError::UnknownValue),
    }
}

/// Nulls the keys of every export of the entity; repeating it is a no-op.
#[rustfmt::skip]
pub async fn shred_keys(pool: &sqlx::PgPool, job: &OpenJob) -> Result<Shred, RunnerDbError> {
    let (organization, project) = entity(job)?;
    if held(job, &holds(pool).await?) {
        return Ok(Shred::Held);
    }
    let mut tx = pool.begin().await.map_err(RunnerDbError::Database)?;
    // `ready` needs its key (CHECK): it loses it in the statement that expires it.
    let expired = sqlx::query!("/*cp:runner_exports_expire*/ UPDATE public.export SET enc_identity=NULL,state='expired',expires_at=now() WHERE organization_id=$1 AND (project_id=$2 OR $2 IS NULL) AND state='ready'",organization,project).execute(&mut *tx).await.map_err(RunnerDbError::Database)?.rows_affected();
    let failed = sqlx::query!("/*cp:runner_exports_fail*/ UPDATE public.export SET enc_identity=NULL,state='failed',error_code='entity_deleted',finished_at=now() WHERE organization_id=$1 AND (project_id=$2 OR $2 IS NULL) AND state IN ('queued','running')",organization,project).execute(&mut *tx).await.map_err(RunnerDbError::Database)?.rows_affected();
    sqlx::query!("/*cp:runner_exports_shred*/ UPDATE public.export SET enc_identity=NULL WHERE organization_id=$1 AND (project_id=$2 OR $2 IS NULL) AND state IN ('expired','failed')",organization,project).execute(&mut *tx).await.map_err(RunnerDbError::Database)?;
    tx.commit().await.map_err(RunnerDbError::Database)?;
    Ok(Shred::Done { expired, failed })
}
