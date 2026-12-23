//! Every statement of the native actor: literal SQL, bind-only values, run as
//! `journal_maint` over the node's local socket. The exact texts are registered
//! in `scripts/ci/journal_policy.json` (`readback_queries`).
use sqlx::Error;
use sqlx::PgPool;
use sqlx::Row as _;
use uuid::Uuid;

/// Facts binding this SQL session to the registered PGDATA and node role.
#[derive(Debug)]
pub struct Session {
    pub in_recovery: bool,
    pub postmaster_start_epoch: i64,
    pub system_identifier: String,
    pub session_user: String,
    pub database_oid: i64,
}

pub async fn session(pool: &PgPool) -> Result<Session, Error> {
    let row = sqlx::query("SELECT pg_catalog.pg_is_in_recovery(), pg_catalog.floor(EXTRACT(EPOCH FROM pg_catalog.pg_postmaster_start_time()))::bigint, (SELECT s.system_identifier::text FROM pg_catalog.pg_control_system() AS s), session_user::text, (SELECT d.oid::bigint FROM pg_catalog.pg_database AS d WHERE d.datname = pg_catalog.current_database())")
        .fetch_one(pool)
        .await?;
    Ok(Session {
        in_recovery: row.try_get(0)?,
        postmaster_start_epoch: row.try_get(1)?,
        system_identifier: row.try_get(2)?,
        session_user: row.try_get(3)?,
        database_oid: row.try_get(4)?,
    })
}

/// One row of `journal.readback_export` (OIDs as bigint).
#[derive(Debug)]
pub struct ExportRow {
    pub row_kind: String,
    pub item_no: Option<i64>,
    pub leaf_oid: Option<i64>,
    pub relation_oid: Option<i64>,
    pub relation_kind: Option<String>,
    pub tablespace_oid: Option<i64>,
    pub relfilenode: Option<i64>,
    pub fork: Option<String>,
    pub segment: Option<i64>,
    pub size_bytes: Option<i64>,
    pub allocated_bytes: Option<i64>,
    pub header: Option<String>,
}

pub async fn export(
    pool: &PgPool,
    operation_id: Uuid,
    phase: &str,
) -> Result<Vec<ExportRow>, Error> {
    let rows = sqlx::query("SELECT e.row_kind, e.item_no, e.leaf_oid::bigint, e.relation_oid::bigint, e.relation_kind, e.tablespace_oid::bigint, e.relfilenode::bigint, e.fork, e.segment, e.size_bytes, e.allocated_bytes, e.header FROM journal.readback_export($1, $2) AS e")
        .bind(operation_id)
        .bind(phase)
        .fetch_all(pool)
        .await?;
    rows.iter()
        .map(|row| {
            Ok(ExportRow {
                row_kind: row.try_get(0)?,
                item_no: row.try_get(1)?,
                leaf_oid: row.try_get(2)?,
                relation_oid: row.try_get(3)?,
                relation_kind: row.try_get(4)?,
                tablespace_oid: row.try_get(5)?,
                relfilenode: row.try_get(6)?,
                fork: row.try_get(7)?,
                segment: row.try_get(8)?,
                size_bytes: row.try_get(9)?,
                allocated_bytes: row.try_get(10)?,
                header: row.try_get(11)?,
            })
        })
        .collect()
}

/// The actor's own catalog read of both leaves (independent of capture):
/// heap, indexes, TOAST and TOAST indexes with their filenodes.
pub async fn catalog(pool: &PgPool, leaves: &[i64]) -> Result<Vec<(i64, String, i64)>, Error> {
    let rows = sqlx::query("SELECT r.relation, r.kind, pg_catalog.pg_relation_filenode(r.relation::oid)::bigint FROM (SELECT c.oid::bigint AS relation, 'heap'::text AS kind FROM pg_catalog.pg_class AS c WHERE c.oid = ANY ($1::bigint[]::oid[]) UNION ALL SELECT i.indexrelid::bigint, 'index'::text FROM pg_catalog.pg_index AS i WHERE i.indrelid = ANY ($1::bigint[]::oid[]) UNION ALL SELECT c.reltoastrelid::bigint, 'toast'::text FROM pg_catalog.pg_class AS c WHERE c.oid = ANY ($1::bigint[]::oid[]) AND c.reltoastrelid <> 0::oid UNION ALL SELECT i.indexrelid::bigint, 'toast_index'::text FROM pg_catalog.pg_class AS c JOIN pg_catalog.pg_index AS i ON i.indrelid = c.reltoastrelid WHERE c.oid = ANY ($1::bigint[]::oid[])) AS r")
        .bind(leaves)
        .fetch_all(pool)
        .await?;
    rows.iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?)))
        .collect()
}

pub async fn replay_lsn(pool: &PgPool) -> Result<Option<String>, Error> {
    let row = sqlx::query("SELECT pg_catalog.pg_last_wal_replay_lsn()::text")
        .fetch_one(pool)
        .await?;
    row.try_get(0)
}

/// Natural checkpoints only: observed, never requested (ADR-0001 §5).
pub async fn checkpoints(pool: &PgPool) -> Result<(i64, i64, String), Error> {
    let row = sqlx::query("SELECT c.num_timed, c.num_requested, pg_catalog.current_setting('checkpoint_timeout') FROM pg_catalog.pg_stat_checkpointer AS c")
        .fetch_one(pool)
        .await?;
    Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?))
}

/// SQLSTATE of a server reply; never the driver text.
pub fn sqlstate(error: &Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .map(|code| code.into_owned())
}
