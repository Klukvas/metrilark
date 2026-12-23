//! Fence, cancel from the copy and `fence_ack` on the control plane
//! (ADR-0007 п. 5, 11). The copy checks before them are the runner's (S14);
//! the functions recheck the state under the job's row lock.
use super::{Refusal, RunnerDbError, refusal};
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// `lifecycle_fence`: the registry number, or the function's refusal.
pub async fn fence(pool: &sqlx::PgPool, job: Uuid) -> Result<Result<i64, Refusal>, RunnerDbError> {
    let result = sqlx::query!(
        "/*cp:runner_fence*/ SELECT public.lifecycle_fence($1) AS registry_seq",
        job
    )
    .fetch_one(pool)
    .await;
    match result {
        Ok(row) => row.registry_seq.map(Ok).ok_or(RunnerDbError::UnknownValue),
        Err(error) => refusal(error).map(Err),
    }
}

/// A `cancelled` the copy holds but the control plane lost with its COMMIT.
pub async fn cancel_from_copy(
    pool: &sqlx::PgPool,
    job: Uuid,
    lifecycle_seq: i64,
    at: DateTime<Utc>,
) -> Result<Result<(), Refusal>, RunnerDbError> {
    let result = sqlx::query!(
        "/*cp:runner_cancel_from_copy*/ SELECT public.lifecycle_cancel_from_copy($1,$2,$3)",
        job,
        lifecycle_seq,
        at
    )
    .execute(pool)
    .await;
    match result {
        Ok(_) => Ok(Ok(())),
        Err(error) => refusal(error).map(Err),
    }
}

/// The registry numbers the job's ack waits for: the entry of a project or
/// organization job (its id is the job's), every key entry of a key job.
pub async fn registry_seqs(
    pool: &sqlx::PgPool,
    job: &super::jobs::OpenJob,
) -> Result<Vec<i64>, RunnerDbError> {
    if job.kind == super::jobs::JobKind::PropertyKeys {
        let project = job.project_id.ok_or(RunnerDbError::UnknownValue)?;
        let rows = sqlx::query!("/*cp:runner_key_entries*/ SELECT registry_seq FROM public.deletion_registry WHERE kind='property_key' AND project_id=$1 AND key_name=ANY($2)",project,&job.property_keys).fetch_all(pool).await.map_err(RunnerDbError::Database)?;
        return Ok(rows.into_iter().map(|row| row.registry_seq).collect());
    }
    let rows = sqlx::query!(
        "/*cp:runner_job_entry*/ SELECT registry_seq FROM public.deletion_registry WHERE id=$1",
        job.id
    )
    .fetch_all(pool)
    .await
    .map_err(RunnerDbError::Database)?;
    Ok(rows.into_iter().map(|row| row.registry_seq).collect())
}

/// True once no entry waits in the outbox: the copy holds every one of them
/// (a row is deleted only after its object is confirmed, S13).
pub async fn registry_in_copy(pool: &sqlx::PgPool, seqs: &[i64]) -> Result<bool, RunnerDbError> {
    if seqs.is_empty() {
        return Ok(false);
    }
    let rows = sqlx::query!("/*cp:runner_registry_uncopied*/ SELECT registry_seq FROM public.registry_copy_outbox WHERE registry_seq=ANY($1)",seqs).fetch_all(pool).await.map_err(RunnerDbError::Database)?;
    Ok(rows.is_empty())
}

/// Records the ack moment, taken on ClickHouse's clock, once.
pub async fn record_ack(
    pool: &sqlx::PgPool,
    job: Uuid,
    at: DateTime<Utc>,
) -> Result<(), RunnerDbError> {
    sqlx::query!("/*cp:runner_fence_ack*/ UPDATE public.deletion_job SET fence_acked_at=$2 WHERE id=$1 AND state='deleting.fenced' AND fence_acked_at IS NULL",job,at).execute(pool).await.map_err(RunnerDbError::Database)?;
    Ok(())
}
