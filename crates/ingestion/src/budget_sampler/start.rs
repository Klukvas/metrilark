//! Start of a leadership (2-01 S6, D1, D4): the ⊥ cursor of a fresh
//! generation 1, then the signed recount of `org_accepted_bytes`. Until the
//! recount committed, the global snapshot row is not written (no snapshot or
//! a stale one → 503 for everybody).
use super::error::SamplerError;
use super::hooks::Hooks;
use super::leader::{bounded, close, connect};
use super::recount::{Interval, LaneBytes, combine, interval};
use super::sql::{self, upkeep};
use super::transaction::{abort, begin_guarded, commit};
use super::types::{AwaitReason, Cursor, Readiness, readiness};
use sqlx::PgConnection;
use sqlx::postgres::PgConnectOptions;
use std::time::Duration;

/// Session bound of the recount (ADR-0001 §7, К-5).
pub const RECOUNT_TIMEOUT: &str = "10min";
/// Client bound of the whole recount: past the 10 min server bounds.
pub const RECOUNT_BOUND: Duration = Duration::from_secs(11 * 60);
/// Client bound of one short write transaction.
pub const WRITE_BOUND: Duration = Duration::from_secs(25);

/// The cheap state check before a recount (the cycle's state statement in
/// its own read snapshot): fail closed by D1, or insert the ⊥ cursor of a
/// fresh generation 1. True if the cursor was inserted.
pub(crate) async fn prepare(connection: &mut PgConnection) -> Result<bool, SamplerError> {
    let state = bounded("prepare", WRITE_BOUND, async {
        sql::begin_read(connection)
            .await
            .map_err(|error| SamplerError::database("prepare_begin", &error))?;
        match sql::state(connection).await {
            Ok(state) => {
                sql::commit(connection)
                    .await
                    .map_err(|error| SamplerError::database("prepare_end", &error))?;
                Ok(state)
            }
            Err(error) => {
                Err(abort(connection, SamplerError::database("prepare_state", &error)).await)
            }
        }
    })
    .await?;
    let cursor = state.cursor.map_err(|_| SamplerError::Closed)?;
    match readiness(state.meta, cursor, state.seed) {
        Readiness::Ready(_) => Ok(false),
        Readiness::InitCursor(_) => ensure_cursor(connection).await,
        Readiness::Closed => Err(SamplerError::Closed),
        Readiness::AwaitingSeed(reason) => Err(SamplerError::AwaitingSeed(reason)),
    }
}

/// Inserts the ⊥ `sampler_cursor` when D1 allows it. True if inserted.
async fn ensure_cursor(connection: &mut PgConnection) -> Result<bool, SamplerError> {
    bounded("init_cursor", WRITE_BOUND, async {
        begin_guarded(connection, None).await?;
        match upkeep::init_cursor(connection).await {
            Ok(inserted) => {
                commit(connection).await?;
                Ok(inserted)
            }
            Err(error) => {
                Err(abort(connection, SamplerError::database("init_cursor", &error)).await)
            }
        }
    })
    .await
}

/// Result of a committed recount, for the event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Recounted {
    pub organizations: u64,
    pub direction: &'static str,
}

/// D4: aggregate in one REPEATABLE READ READ ONLY snapshot on a separate
/// session (10 min bounds set before BEGIN, closed afterwards), then write
/// the result on the leader session under a CAS of both cursors.
pub(crate) async fn recount(
    options: &PgConnectOptions,
    leader: &mut PgConnection,
    hooks: &Hooks,
) -> Result<Recounted, SamplerError> {
    let (journal, sampler, interval, rows) =
        bounded("recount", RECOUNT_BOUND, aggregate(options, hooks))
            .await
            .map_err(SamplerError::on_recount_session)?;
    bounded("recount_write", WRITE_BOUND, async {
        begin_guarded(leader, Some(sampler.origin)).await?;
        let written = write(leader, sampler, journal, &rows).await;
        match written {
            Ok(()) => commit(leader).await,
            Err(error) => Err(abort(leader, error).await),
        }
    })
    .await?;
    hooks.observe("recount_committed");
    let direction = match interval {
        Interval::Empty => "none",
        Interval::Add { .. } => "add",
        Interval::Subtract { .. } => "subtract",
    };
    Ok(Recounted {
        organizations: u64::try_from(rows.len()).unwrap_or(u64::MAX),
        direction,
    })
}

type Aggregated = (Cursor, Cursor, Interval, Vec<LaneBytes>);

async fn aggregate(options: &PgConnectOptions, hooks: &Hooks) -> Result<Aggregated, SamplerError> {
    let mut session = connect(options).await?;
    upkeep::recount_timeouts(&mut session)
        .await
        .map_err(|error| SamplerError::database("recount_timeouts", &error))?;
    let (statement, statement_source, transaction, transaction_source) =
        upkeep::recount_timeout_proof(&mut session)
            .await
            .map_err(|error| SamplerError::database("recount_timeouts", &error))?;
    if statement != RECOUNT_TIMEOUT
        || transaction != RECOUNT_TIMEOUT
        || statement_source != "session"
        || transaction_source != "session"
    {
        return Err(SamplerError::SessionInvariant(
            super::leader::RECOUNT_TIMEOUTS,
        ));
    }
    sql::begin_read(&mut session)
        .await
        .map_err(|error| SamplerError::database("recount_begin", &error))?;
    let aggregated = in_snapshot(&mut session, hooks).await;
    // Read only: ending the snapshot cannot lose a write. The session is
    // closed either way and never reused.
    if aggregated.is_ok() {
        sql::commit(&mut session)
            .await
            .map_err(|error| SamplerError::database("recount_end", &error))?;
        close(session).await;
    }
    aggregated
}

async fn in_snapshot(
    session: &mut PgConnection,
    hooks: &Hooks,
) -> Result<Aggregated, SamplerError> {
    let cursors = upkeep::cursors(session)
        .await
        .map_err(|error| SamplerError::database("recount_cursors", &error))?;
    let invalid = |reason| SamplerError::InvalidRow {
        step: "recount_cursors",
        reason,
    };
    let journal = cursors
        .journal
        .map_err(invalid)?
        .ok_or(SamplerError::AwaitingSeed(AwaitReason::NotBootstrapped))?;
    let sampler = cursors
        .sampler
        .map_err(invalid)?
        .ok_or(SamplerError::AwaitingSeed(AwaitReason::CursorMissing))?;
    let interval = interval(journal, sampler).map_err(SamplerError::Recount)?;
    let processed = upkeep::processed(session)
        .await
        .map_err(|error| SamplerError::database("recount_processed", &error))?;
    let sums = match interval {
        Interval::Empty => Vec::new(),
        Interval::Add { lower, upper } | Interval::Subtract { lower, upper } => {
            upkeep::interval_sums(session, lower, upper)
                .await
                .map_err(|error| SamplerError::database("recount_sums", &error))?
        }
    };
    hooks.observe("recount_snapshot");
    hooks.during_recount().await;
    let rows = combine(&processed, interval, &sums).map_err(SamplerError::Recount)?;
    Ok((journal, sampler, interval, rows))
}

async fn write(
    leader: &mut PgConnection,
    sampler: Cursor,
    journal: Cursor,
    rows: &[LaneBytes],
) -> Result<(), SamplerError> {
    let unchanged = upkeep::recount_cas(leader, sampler, journal)
        .await
        .map_err(|error| SamplerError::database("recount_cas", &error))?;
    if !unchanged {
        return Err(SamplerError::CasConflict);
    }
    upkeep::write_recount(leader, rows)
        .await
        .map_err(|error| SamplerError::database("recount_write", &error))
}
