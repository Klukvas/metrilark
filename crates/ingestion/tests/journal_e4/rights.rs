//! Actual `journal_guard` LOGIN: exactly ADR-0001 §3/§12, nothing more.
use crate::fixture::{exec, parameter, reset};
use crate::support::{env, ingest_connection, sqlstate};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection, PgConnection};
use std::str::FromStr;

async fn guard_login() -> PgConnection {
    let url = env("METRILARK_E3_ADMIN_URL").replacen("postgres@", "journal_guard@", 1);
    let options = PgConnectOptions::from_str(&url)
        .expect("url")
        .ssl_mode(PgSslMode::Disable);
    PgConnection::connect_with(&options)
        .await
        .expect("journal_guard LOGIN")
}

async fn allowed(connection: &mut PgConnection, sql: &str) {
    crate::support::exec(&mut *connection, sql)
        .await
        .unwrap_or_else(|error| panic!("allowed for journal_guard: {sql}: {}", sqlstate(&error)));
}

async fn denied(connection: &mut PgConnection, sql: &str) {
    let error = crate::support::exec(&mut *connection, sql)
        .await
        .expect_err(sql);
    assert_eq!(sqlstate(&error), "42501", "permission denied: {sql}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn journal_guard_login_has_exactly_its_rights() {
    let admin = reset().await;
    let mut guard = guard_login().await;
    let (user, commit): (String, String) =
        sqlx::query_as("SELECT session_user::text, current_setting('synchronous_commit')")
            .fetch_one(&mut guard)
            .await
            .expect("session");
    assert_eq!((user.as_str(), commit.as_str()), ("journal_guard", "local"));
    // Allowed: the log (SELECT/INSERT/DELETE), the heartbeat, the parameter, reload.
    allowed(
        &mut guard,
        "SELECT mode, at, from_lsn, to_lsn, caught_up_lsn FROM journal.durability_log",
    )
    .await;
    allowed(
        &mut guard,
        "INSERT INTO journal.durability_log (mode, at) VALUES ('synchronous', clock_timestamp())",
    )
    .await;
    allowed(
        &mut guard,
        "DELETE FROM journal.durability_log WHERE at < clock_timestamp()",
    )
    .await;
    allowed(
        &mut guard,
        "INSERT INTO journal.guard_disk (free_bytes, at) VALUES (1, clock_timestamp())",
    )
    .await;
    allowed(
        &mut guard,
        "UPDATE journal.guard_disk SET free_bytes = 2, at = clock_timestamp()",
    )
    .await;
    allowed(
        &mut guard,
        "ALTER SYSTEM SET synchronous_standby_names = 'journal_standby'",
    )
    .await;
    allowed(&mut guard, "SELECT pg_reload_conf()").await;
    assert_eq!(parameter(&admin).await, "journal_standby");
    // pg_monitor: other roles' activity is visible, not '<insufficient privilege>'.
    let visible: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE usename = 'postgres' AND query <> '<insufficient privilege>'")
        .fetch_one(&mut guard)
        .await
        .expect("activity");
    assert!(visible > 0);
    // pg_signal_backend: terminate a non-superuser backend; never a superuser's.
    let mut ingest = ingest_connection().await;
    let ingest_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut ingest)
        .await
        .expect("pid");
    let killed: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
        .bind(ingest_pid)
        .fetch_one(&mut guard)
        .await
        .expect("terminate ingest_writer");
    assert!(killed);
    let superuser: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&admin)
        .await
        .expect("pid");
    denied(
        &mut guard,
        &format!("SELECT pg_terminate_backend({superuser})"),
    )
    .await;
    // Denied: other parameters, journal/key/meta reads, log UPDATE, snapshot writes, owners.
    for sql in [
        "ALTER SYSTEM SET work_mem = '8MB'",
        "ALTER SYSTEM SET synchronous_commit = 'off'",
        "SELECT event_id FROM journal.event LIMIT 0",
        "SELECT event_id FROM journal.dedup_event_key LIMIT 0",
        "SELECT name FROM journal.dedup_business_key LIMIT 0",
        "SELECT epoch FROM journal.journal_meta",
        "SELECT mode FROM journal.budget_snapshot",
        "SELECT free_bytes FROM journal.guard_disk",
        "UPDATE journal.durability_log SET mode = 'degraded'",
        "INSERT INTO journal.budget_snapshot (scope, unprocessed_bytes, organization_unprocessed_bytes, side_pool_bytes, organization_side_bytes, key_bytes, organization_key_bytes, free_bytes, mode, n_live, horizon_lag_ms, written_at) VALUES ('global', 0, 0, 0, 0, 0, 0, 0, 'degraded', 1, 0, now())",
        "UPDATE journal.budget_snapshot SET mode = 'degraded'",
        "SET ROLE journal_owner",
        "SET ROLE journal_maint",
        "SET ROLE pg_monitor",
        "SET ROLE pg_signal_backend",
        "SELECT journal.standby_flush_lsn()",
        "CREATE TABLE journal.guard_probe (x integer)",
    ] {
        denied(&mut guard, sql).await;
    }
    exec(
        &admin,
        "DELETE FROM journal.durability_log; DELETE FROM journal.guard_disk",
    )
    .await;
}
