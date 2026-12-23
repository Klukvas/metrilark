//! The job's step transitions (ADR-0007 п. 13) through `lifecycle_advance`,
//! and the proof the verifying step leaves before `deleted`.
use super::{Refusal, RunnerDbError, refusal};
use uuid::Uuid;

/// A state `lifecycle_advance` moves a job to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Advance {
    Purging,
    Verifying,
    Deleted,
}

impl Advance {
    pub fn as_str(self) -> &'static str {
        match self {
            Advance::Purging => "deleting.purging",
            Advance::Verifying => "deleting.verifying",
            Advance::Deleted => "deleted",
        }
    }
}

/// The function's `lifecycle_seq`, or its refusal. Repeating the state the
/// job is already in is a no-op, so a lost answer is safe to repeat.
pub async fn advance(
    pool: &sqlx::PgPool,
    job: Uuid,
    to: Advance,
) -> Result<Result<i64, Refusal>, RunnerDbError> {
    let result = sqlx::query!(
        "/*cp:runner_advance*/ SELECT public.lifecycle_advance($1,$2) AS lifecycle_seq",
        job,
        to.as_str()
    )
    .fetch_one(pool)
    .await;
    match result {
        Ok(row) => row.lifecycle_seq.map(Ok).ok_or(RunnerDbError::UnknownValue),
        Err(error) => refusal(error).map(Err),
    }
}

/// The verifying step's proof (ADR-0007 п. 12), written before `deleted`.
pub async fn record_verification(
    pool: &sqlx::PgPool,
    job: Uuid,
    proof: &serde_json::Value,
) -> Result<(), RunnerDbError> {
    sqlx::query!("/*cp:runner_verification*/ UPDATE public.deletion_job SET verification=$2 WHERE id=$1 AND state='deleting.verifying'",job,proof).execute(pool).await.map_err(RunnerDbError::Database)?;
    Ok(())
}
