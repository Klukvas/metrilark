//! Literal SQL of the `journal_purge` step. Registered in `journal_policy.json`
//! (`purge_queries`). Runs as `journal_maint` on journal-pg.
use chrono::{DateTime, Utc};
use sqlx::Error;
use sqlx::PgConnection;
use sqlx::Row as _;
use uuid::Uuid;

/// Purge shares the cleanup key (10601, 4): `cleanup_bound` requires it, and
/// cleanup must not stage or drop a leaf this step is deleting from.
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

/// Hourly leaves of the three purged tables: (parent name, lower bound).
#[rustfmt::skip]
pub async fn leaves(conn: &mut PgConnection) -> Result<Vec<(String, DateTime<Utc>)>, Error> {
    let rows = sqlx::query("SELECT p.relname::text, pg_catalog.substring(pg_catalog.pg_get_expr(c.relpartbound, c.oid), '^FOR VALUES FROM [(]''([^'']+)''[)] TO [(]''[^'']+''[)]$')::timestamptz FROM pg_catalog.pg_inherits AS h JOIN pg_catalog.pg_class AS c ON c.oid = h.inhrelid JOIN pg_catalog.pg_class AS p ON p.oid = h.inhparent WHERE h.inhparent IN ('journal.event'::regclass, 'journal.dedup_event_key'::regclass, 'journal.dedup_business_key'::regclass) AND NOT h.inhdetachpending ORDER BY 2, 1")
        .fetch_all(&mut *conn)
        .await?;
    rows.iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
        .collect()
}

#[derive(Debug)]
pub struct Batch {
    pub verdict: String,
    pub deleted: i64,
}

// The literal stays on one line: the source scanner requires `sqlx::query("...")`.
#[rustfmt::skip]
pub async fn purge_batch(conn: &mut PgConnection, leaf: &Leaf<'_>, batch_limit: i32) -> Result<Batch, Error> {
    let row = sqlx::query("SELECT b.verdict, b.deleted FROM journal.purge_batch($1, $2, $3, $4, $5, $6) AS b")
        .bind(leaf.relation)
        .bind(leaf.hour)
        .bind(leaf.organization_id)
        .bind(leaf.project_id)
        .bind(leaf.environment_ids)
        .bind(batch_limit)
        .fetch_one(&mut *conn)
        .await?;
    Ok(Batch {
        verdict: row.try_get(0)?,
        deleted: row.try_get(1)?,
    })
}

pub async fn purge_count(conn: &mut PgConnection, leaf: &Leaf<'_>) -> Result<i64, Error> {
    let row = sqlx::query("SELECT journal.purge_count($1, $2, $3, $4, $5)")
        .bind(leaf.relation)
        .bind(leaf.hour)
        .bind(leaf.organization_id)
        .bind(leaf.project_id)
        .bind(leaf.environment_ids)
        .fetch_one(&mut *conn)
        .await?;
    row.try_get(0)
}

/// One leaf of one relation, with the scope it is purged for.
#[derive(Debug)]
pub struct Leaf<'a> {
    pub relation: &'a str,
    pub hour: DateTime<Utc>,
    pub organization_id: Uuid,
    pub project_id: Option<Uuid>,
    pub environment_ids: &'a [Uuid],
}
