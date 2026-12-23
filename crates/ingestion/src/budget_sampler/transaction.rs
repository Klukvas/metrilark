//! Write-transaction helpers shared by the cycle, the recount and key upkeep.
use super::error::SamplerError;
use super::sql;
use super::types::{AwaitReason, Origin, Readiness, readiness};
use sqlx::PgConnection;
use std::time::Duration;

/// Bound of ROLLBACK after a known failure (as the writer engine, S3).
const ROLLBACK_BOUND: Duration = Duration::from_secs(1);

/// BEGIN READ WRITE and the fail-closed guard: the leader lock is held by
/// this session; with `expected`, `journal_meta` is still active, without an
/// operation or seed, and of that origin.
pub(crate) async fn begin_guarded(
    connection: &mut PgConnection,
    expected: Option<Origin>,
) -> Result<(), SamplerError> {
    sql::begin_write(connection)
        .await
        .map_err(|error| SamplerError::database("begin_write", &error))?;
    let checked = check(connection, expected).await;
    match checked {
        Ok(()) => Ok(()),
        Err(error) => Err(abort(connection, error).await),
    }
}

async fn check(
    connection: &mut PgConnection,
    expected: Option<Origin>,
) -> Result<(), SamplerError> {
    let guard = sql::guard(connection)
        .await
        .map_err(|error| SamplerError::database("guard", &error))?;
    if !guard.lock_held {
        return Err(SamplerError::NotLeader);
    }
    let Some(expected) = expected else {
        return Ok(());
    };
    let cursors = sql::upkeep::cursors(connection)
        .await
        .map_err(|error| SamplerError::database("guard_cursor", &error))?;
    let cursor = cursors.sampler.map_err(|_| SamplerError::Closed)?;
    if cursor.is_some_and(|cursor| cursor.origin != expected) {
        return Err(SamplerError::Closed);
    }
    match readiness(guard.meta, cursor, guard.seed) {
        Readiness::Ready(_) => Ok(()),
        Readiness::Closed => Err(SamplerError::Closed),
        Readiness::AwaitingSeed(reason) => Err(SamplerError::AwaitingSeed(reason)),
        Readiness::InitCursor(_) => Err(SamplerError::AwaitingSeed(AwaitReason::CursorMissing)),
    }
}

/// Ends a failed transaction: ROLLBACK within 1 s when the connection state
/// is known; otherwise (or if ROLLBACK fails) the error says "discard".
pub(crate) async fn abort(connection: &mut PgConnection, error: SamplerError) -> SamplerError {
    if error.discards_connection() {
        return error;
    }
    match tokio::time::timeout(ROLLBACK_BOUND, sql::rollback(connection)).await {
        Ok(Ok(())) => error,
        Ok(Err(_)) | Err(_) => SamplerError::Database {
            step: "rollback",
            sqlstate: None,
        },
    }
}

/// A failed COMMIT has an unknown outcome: the connection is always discarded
/// (no SQLSTATE kept), and the next leader's cursor CAS tells what happened.
pub(crate) async fn commit(connection: &mut PgConnection) -> Result<(), SamplerError> {
    sql::commit(connection)
        .await
        .map_err(|_| SamplerError::Database {
            step: "commit",
            sqlstate: None,
        })
}
