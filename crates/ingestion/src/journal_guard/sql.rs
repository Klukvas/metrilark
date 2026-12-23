//! Every statement of the guard: literal SQL, bind-only values, autocommit
//! (ALTER SYSTEM cannot run in a transaction block). The exact texts are
//! registered in `scripts/ci/journal_policy.json` (`guard_queries`) and
//! checked by `scripts/ci/cp_source_checks.py`. Session settings of the role:
//! `synchronous_commit = local` (log rows never wait for the standby).
use crate::journal_pg::parse_lsn;
use sqlx::Error;
use sqlx::PgPool;
use sqlx::Row as _;

/// The session contract the guard runs under (actual LOGIN, ADR-0001 §3/§7).
#[derive(Debug)]
pub struct Session {
    pub session_user: String,
    pub synchronous_commit: String,
    pub allow_degraded: Option<String>,
}

pub async fn session(pool: &PgPool) -> Result<Session, Error> {
    let row = sqlx::query("SELECT session_user::text, pg_catalog.current_setting('synchronous_commit'), pg_catalog.current_setting('journal.allow_degraded', true)")
        .fetch_one(pool)
        .await?;
    Ok(Session {
        session_user: row.try_get(0)?,
        synchronous_commit: row.try_get(1)?,
        allow_degraded: row.try_get(2)?,
    })
}

/// A single, fresh host connection during the pre-promotion drain. Match
/// journal.reserve's writer list exactly, including idle sessions. No row
/// unless the observer itself is visible as the local guard on this journal.
pub async fn writer_sessions(pool: &PgPool) -> Result<(bool, i64), Error> {
    let row = sqlx::query("SELECT pg_catalog.pg_is_in_recovery(), pg_catalog.count(*) FILTER (WHERE a.pid <> pg_catalog.pg_backend_pid() AND a.usename IN ('ingest_writer','worker_reader','ledger_journal','budget_sampler','journal_guard','journal_maint')) FROM pg_catalog.pg_stat_activity a WHERE a.datname = pg_catalog.current_database() HAVING session_user = 'journal_guard' AND current_user = 'journal_guard' AND pg_catalog.current_database() = 'metrilark_journal' AND pg_catalog.current_setting('synchronous_commit') = 'local' AND pg_catalog.inet_server_addr() IS NULL AND pg_catalog.bool_or(a.pid = pg_catalog.pg_backend_pid() AND a.usename = 'journal_guard')")
        .fetch_one(pool)
        .await?;
    Ok((row.try_get(0)?, row.try_get(1)?))
}

/// Node-local observation. On a standby only replay is evidence that
/// the WAL has actually been applied. Do not substitute receive LSN.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryObservation {
    pub system: u64,
    pub timeline: u32,
    pub database: i64,
    pub started: chrono::DateTime<chrono::Utc>,
    pub standby: bool,
    pub durable: u64,
    pub writers: i64,
}

pub async fn recovery_observation(pool: &PgPool) -> Result<RecoveryObservation, Error> {
    let row = sqlx::query("SELECT cs.system_identifier, ck.timeline_id::bigint, d.oid::bigint, pg_catalog.pg_postmaster_start_time(), pg_catalog.pg_is_in_recovery(), CASE WHEN pg_catalog.pg_is_in_recovery() THEN pg_catalog.pg_last_wal_replay_lsn() ELSE pg_catalog.pg_current_wal_flush_lsn() END::text, (SELECT pg_catalog.count(*) FROM pg_catalog.pg_stat_activity a WHERE a.datname=d.datname AND a.pid<>pg_catalog.pg_backend_pid() AND a.usename IN ('ingest_writer','worker_reader','ledger_journal','budget_sampler','journal_guard','journal_maint')) FROM pg_catalog.pg_control_system() cs CROSS JOIN pg_catalog.pg_control_checkpoint() ck CROSS JOIN pg_catalog.pg_database d WHERE d.datname=pg_catalog.current_database() AND d.datname='metrilark_journal' AND session_user='journal_guard' AND current_user='journal_guard' AND pg_catalog.current_setting('synchronous_commit')='local' AND pg_catalog.inet_server_addr() IS NULL AND EXISTS (SELECT FROM pg_catalog.pg_stat_activity a WHERE a.pid=pg_catalog.pg_backend_pid() AND a.usename='journal_guard' AND a.datname=d.datname)")
        .fetch_one(pool).await?;
    Ok(RecoveryObservation {
        system: row.try_get::<i64, _>(0)? as u64,
        timeline: u32::try_from(row.try_get::<i64, _>(1)?).map_err(|_| Error::RowNotFound)?,
        database: row.try_get(2)?,
        started: row.try_get(3)?,
        standby: row.try_get(4)?,
        durable: parse_lsn(row.try_get(5)?)
            .filter(|v| *v > 0)
            .ok_or(Error::RowNotFound)?,
        writers: row.try_get(6)?,
    })
}

pub async fn in_recovery(pool: &PgPool) -> Result<bool, Error> {
    let row = sqlx::query("SELECT pg_catalog.pg_is_in_recovery()")
        .fetch_one(pool)
        .await?;
    row.try_get(0)
}

/// Effective parameter, the last `durability_log` row and its age in ms.
#[derive(Debug)]
pub struct LastState {
    pub parameter: String,
    pub mode: Option<String>,
    pub age_ms: Option<i64>,
}

pub async fn last_state(pool: &PgPool) -> Result<LastState, Error> {
    let row = sqlx::query("SELECT pg_catalog.current_setting('synchronous_standby_names'), l.mode, (EXTRACT(EPOCH FROM pg_catalog.clock_timestamp() - l.at) * 1000)::bigint FROM (SELECT 1) AS one LEFT JOIN LATERAL (SELECT d.mode, d.at FROM journal.durability_log d ORDER BY d.at DESC LIMIT 1) AS l ON true")
        .fetch_one(pool)
        .await?;
    Ok(LastState {
        parameter: row.try_get(0)?,
        mode: row.try_get(1)?,
        age_ms: row.try_get(2)?,
    })
}

/// One primary observation (pg_monitor makes other roles' fields visible).
#[derive(Debug)]
pub struct Observed {
    pub parameter: String,
    pub sync_streaming: bool,
    pub sync_flush: Option<u64>,
    pub return_ready: bool,
    pub syncrep_stalled: bool,
}

pub async fn observe(
    pool: &PgPool,
    return_lag_bytes: i64,
    syncrep_entry_ms: i64,
) -> Result<Observed, Error> {
    let row = sqlx::query("SELECT pg_catalog.current_setting('synchronous_standby_names'), EXISTS (SELECT FROM pg_catalog.pg_stat_replication r WHERE r.state = 'streaming' AND r.sync_state = 'sync'), (SELECT pg_catalog.max(r.flush_lsn)::text FROM pg_catalog.pg_stat_replication r WHERE r.state = 'streaming' AND r.sync_state = 'sync'), EXISTS (SELECT FROM pg_catalog.pg_stat_replication r WHERE r.application_name = 'journal_standby' AND r.state = 'streaming' AND r.flush_lsn IS NOT NULL AND pg_catalog.pg_wal_lsn_diff(pg_catalog.pg_current_wal_lsn(), r.flush_lsn) < $1::bigint), EXISTS (SELECT FROM pg_catalog.pg_stat_activity a WHERE a.usename = 'ingest_writer' AND a.wait_event = 'SyncRep' AND pg_catalog.clock_timestamp() - a.query_start > $2::bigint * interval '1 millisecond')")
        .bind(return_lag_bytes)
        .bind(syncrep_entry_ms)
        .fetch_one(pool)
        .await?;
    Ok(Observed {
        parameter: row.try_get(0)?,
        sync_streaming: row.try_get(1)?,
        sync_flush: lsn(row.try_get(2)?),
        return_ready: row.try_get(3)?,
        syncrep_stalled: row.try_get(4)?,
    })
}

pub async fn current_wal_lsn(pool: &PgPool) -> Result<Option<u64>, Error> {
    let row = sqlx::query("SELECT pg_catalog.pg_current_wal_lsn()::text")
        .fetch_one(pool)
        .await?;
    Ok(lsn(row.try_get(0)?))
}

/// Appended rows are strictly ordered by `at`, even if the clock steps back.
pub async fn log_degraded(pool: &PgPool, from_lsn: Option<String>) -> Result<(), Error> {
    sqlx::query("INSERT INTO journal.durability_log (mode, at, from_lsn, to_lsn, caught_up_lsn) SELECT 'degraded', GREATEST(pg_catalog.clock_timestamp(), pg_catalog.max(d.at) + interval '1 microsecond'), $1::pg_lsn, NULL, NULL FROM journal.durability_log d")
        .bind(from_lsn)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn log_synchronous(
    pool: &PgPool,
    to_lsn: String,
    caught_up: String,
) -> Result<(), Error> {
    sqlx::query("INSERT INTO journal.durability_log (mode, at, from_lsn, to_lsn, caught_up_lsn) SELECT 'synchronous', GREATEST(pg_catalog.clock_timestamp(), pg_catalog.max(d.at) + interval '1 microsecond'), NULL, $1::pg_lsn, $2::pg_lsn FROM journal.durability_log d")
        .bind(to_lsn)
        .bind(caught_up)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn clear_standby_names(pool: &PgPool) -> Result<(), Error> {
    sqlx::query("ALTER SYSTEM SET synchronous_standby_names = ''")
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn restore_standby_names(pool: &PgPool) -> Result<(), Error> {
    sqlx::query("ALTER SYSTEM SET synchronous_standby_names = 'journal_standby'")
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn reload(pool: &PgPool) -> Result<bool, Error> {
    let row = sqlx::query("SELECT pg_catalog.pg_reload_conf()")
        .fetch_one(pool)
        .await?;
    row.try_get(0)
}

/// Reaper (ADR-0001 §7): terminate, never cancel. Targets are fixed by role.
pub async fn reap(
    pool: &PgPool,
    xact_ms: i64,
    sampler_ms: i64,
) -> Result<Vec<(i32, String, bool)>, Error> {
    let rows = sqlx::query("WITH targets AS MATERIALIZED (SELECT a.pid, a.usename::text AS role FROM pg_catalog.pg_stat_activity a WHERE a.pid <> pg_catalog.pg_backend_pid() AND ((a.usename = 'ingest_writer' AND a.wait_event = 'SyncRep' AND pg_catalog.clock_timestamp() - a.xact_start > $1::bigint * interval '1 millisecond') OR (a.usename IN ('journal_maint', 'ledger_journal', 'budget_sampler', 'failover') AND a.backend_xid IS NOT NULL AND pg_catalog.clock_timestamp() - a.xact_start > $1::bigint * interval '1 millisecond') OR (a.usename = 'budget_sampler' AND pg_catalog.clock_timestamp() - a.xact_start > $2::bigint * interval '1 millisecond'))) SELECT t.pid, t.role, pg_catalog.pg_terminate_backend(t.pid) FROM targets AS t")
        .bind(xact_ms)
        .bind(sampler_ms)
        .fetch_all(pool)
        .await?;
    rows.iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?)))
        .collect()
}

/// Heartbeat of the single `guard_disk` row: UPDATE needs no SELECT right.
// Kept unformatted: the source boundary check needs the literal inside the call.
#[rustfmt::skip]
pub async fn heartbeat(pool: &PgPool, free_bytes: i64) -> Result<(), Error> {
    let updated = sqlx::query("UPDATE journal.guard_disk SET free_bytes = $1, at = pg_catalog.clock_timestamp()")
        .bind(free_bytes)
        .execute(pool)
        .await?
        .rows_affected();
    if updated == 0 {
        sqlx::query("INSERT INTO journal.guard_disk (free_bytes, at) VALUES ($1, pg_catalog.clock_timestamp())")
            .bind(free_bytes)
            .execute(pool)
            .await?;
    }
    Ok(())
}

/// К-37: rows older than 13 months; the last row (current mode) always stays.
pub async fn retention(pool: &PgPool) -> Result<u64, Error> {
    let done = sqlx::query("DELETE FROM journal.durability_log AS d WHERE d.at < pg_catalog.clock_timestamp() - interval '13 months' AND d.at < (SELECT pg_catalog.max(l.at) FROM journal.durability_log AS l)")
        .execute(pool)
        .await?;
    Ok(done.rows_affected())
}

fn lsn(text: Option<String>) -> Option<u64> {
    text.as_deref().and_then(parse_lsn)
}

/// SQLSTATE of a server reply; never the driver text.
pub fn sqlstate(error: &Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .map(|code| code.into_owned())
}
