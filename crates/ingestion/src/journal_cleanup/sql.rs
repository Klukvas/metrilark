//! Literal SQL of the cleanup session. Registered in `journal_policy.json`
//! (`cleanup_queries`). Identifiers of leaves never appear except the fixed
//! staged name `journal_part.event_detaching`.
use chrono::{DateTime, Utc};
use sqlx::Error;
use sqlx::PgConnection;
use sqlx::Row as _;

// Cleanup owns (10601, 4), independently of lifecycle (3) and sampler (5).
// The key is taken and released only through the journal_maint leader
// functions: direct advisory functions are revoked from PUBLIC.
pub async fn try_lock(conn: &mut PgConnection) -> Result<bool, Error> {
    let row = sqlx::query("SELECT journal.cleanup_leader_try()")
        .fetch_one(&mut *conn)
        .await?;
    row.try_get(0)
}

pub async fn unlock(conn: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("SELECT journal.cleanup_leader_release()")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub async fn timeouts_5s(conn: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("SELECT pg_catalog.set_config('statement_timeout', '5s', false), pg_catalog.set_config('transaction_timeout', '5s', false), pg_catalog.set_config('lock_timeout', '1s', false)")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub async fn timeouts_detach(conn: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("SELECT pg_catalog.set_config('statement_timeout', '11min', false), pg_catalog.set_config('transaction_timeout', '11min', false), pg_catalog.set_config('lock_timeout', '11min', false)")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub struct Pause {
    pub paused_at: Option<DateTime<Utc>>,
    pub now: DateTime<Utc>,
}

#[rustfmt::skip]
pub async fn pause(conn: &mut PgConnection) -> Result<Pause, Error> {
    let row = sqlx::query("SELECT m.maint_paused_at, pg_catalog.clock_timestamp() FROM journal.journal_meta AS m")
        .fetch_one(&mut *conn)
        .await?;
    Ok(Pause {
        paused_at: row.try_get(0)?,
        now: row.try_get(1)?,
    })
}

pub async fn create_event_leaf(conn: &mut PgConnection, hour: DateTime<Utc>) -> Result<i64, Error> {
    let row = sqlx::query("SELECT journal.lifecycle_create_leaf($1, $2)::bigint")
        .bind("event")
        .bind(hour)
        .fetch_one(&mut *conn)
        .await?;
    row.try_get(0)
}

pub async fn begin(conn: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("BEGIN ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub async fn commit(conn: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("COMMIT").execute(&mut *conn).await?;
    Ok(())
}

pub async fn rollback(conn: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("ROLLBACK").execute(&mut *conn).await?;
    Ok(())
}

pub struct Candidate {
    pub verdict: String,
    pub hour: Option<DateTime<Utc>>,
    pub replay: bool,
}

pub async fn candidate(
    conn: &mut PgConnection,
    retention_seconds: i64,
    byte_limit: i64,
) -> Result<Candidate, Error> {
    // The literal stays on one line: the source scanner requires `sqlx::query("...")`.
    #[rustfmt::skip]
    let row = sqlx::query("SELECT c.verdict, c.hour, c.replay FROM journal.cleanup_candidate($1, $2) AS c")
        .bind(retention_seconds)
    .bind(byte_limit)
    .fetch_one(&mut *conn)
    .await?;
    Ok(Candidate {
        verdict: row.try_get(0)?,
        hour: row.try_get(1)?,
        replay: row.try_get(2)?,
    })
}

pub async fn stage(
    conn: &mut PgConnection,
    hour: DateTime<Utc>,
    retention_seconds: i64,
    byte_limit: i64,
) -> Result<String, Error> {
    let row = sqlx::query("SELECT journal.cleanup_stage_event($1, $2, $3)")
        .bind(hour)
        .bind(retention_seconds)
        .bind(byte_limit)
        .fetch_one(&mut *conn)
        .await?;
    row.try_get(0)
}

pub struct Staged {
    pub attached: bool,
    pub pending: bool,
}

pub async fn staged(conn: &mut PgConnection) -> Result<Option<Staged>, Error> {
    let row = sqlx::query("SELECT h.inhrelid IS NOT NULL, COALESCE(h.inhdetachpending, false) FROM pg_catalog.pg_class AS c LEFT JOIN pg_catalog.pg_inherits AS h ON h.inhrelid = c.oid WHERE c.oid = to_regclass('journal_part.event_detaching')")
        .fetch_optional(&mut *conn)
        .await?;
    row.map(|row| {
        Ok(Staged {
            attached: row.try_get(0)?,
            pending: row.try_get(1)?,
        })
    })
    .transpose()
}

#[rustfmt::skip]
pub async fn detach(conn: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("ALTER TABLE journal.event DETACH PARTITION journal_part.event_detaching CONCURRENTLY")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub async fn finalize(conn: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("ALTER TABLE journal.event DETACH PARTITION journal_part.event_detaching FINALIZE")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub async fn staged_hour(conn: &mut PgConnection) -> Result<Option<DateTime<Utc>>, Error> {
    let row = sqlx::query("SELECT CASE WHEN pg_catalog.obj_description(c.oid, 'pg_class') ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2}$' THEN pg_catalog.obj_description(c.oid, 'pg_class')::timestamp AT TIME ZONE 'UTC' END FROM pg_catalog.pg_class AS c WHERE c.oid = to_regclass('journal_part.event_detaching')")
        .fetch_optional(&mut *conn)
        .await?;
    row.map(|row| row.try_get(0)).transpose()
}

pub async fn drop_staged(
    conn: &mut PgConnection,
    retention_seconds: i64,
    byte_limit: i64,
) -> Result<String, Error> {
    let row = sqlx::query("SELECT journal.cleanup_drop_staged($1, $2)")
        .bind(retention_seconds)
        .bind(byte_limit)
        .fetch_one(&mut *conn)
        .await?;
    row.try_get(0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deleted {
    pub verdict: String,
    pub deleted: i64,
}

pub async fn delete(
    conn: &mut PgConnection,
    hour: DateTime<Utc>,
    organization_id: Option<uuid::Uuid>,
    break_glass: bool,
) -> Result<Deleted, Error> {
    let row =
        sqlx::query("SELECT d.verdict, d.deleted FROM journal.cleanup_delete($1, $2, $3) AS d")
            .bind(hour)
            .bind(organization_id)
            .bind(break_glass)
            .fetch_one(&mut *conn)
            .await?;
    Ok(Deleted {
        verdict: row.try_get(0)?,
        deleted: row.try_get(1)?,
    })
}

pub async fn count(conn: &mut PgConnection, hour: DateTime<Utc>) -> Result<i64, Error> {
    let row = sqlx::query("SELECT journal.cleanup_count($1)")
        .bind(hour)
        .fetch_one(&mut *conn)
        .await?;
    row.try_get(0)
}
