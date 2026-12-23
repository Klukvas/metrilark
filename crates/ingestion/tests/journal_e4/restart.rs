//! Start-up reconciliation of the parameter against the last log row.
use crate::fixture::{
    Build, Guard, Scaled, await_log_len, exec, log_rows, parameter, primary_port, reset,
    set_standby_names,
};
use crate::support::{Standby, await_sync_standby};
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn killed_during_degradation_continues_without_new_rows() {
    let admin = reset().await;
    let first = Guard::on_primary(Build::Plain, Scaled::default()).await;
    let mut standby = Standby::stop();
    first
        .await_event("journal_guard_degraded", Duration::from_secs(14))
        .await;
    crate::fixture::await_parameter(&admin, "").await;
    first.kill().await;
    let second = Guard::on_primary(Build::Plain, Scaled::default()).await;
    let line = second
        .await_event("journal_guard_reconciled", Duration::ZERO)
        .await;
    assert!(
        line.contains("\"guard_decision\":\"continue_degraded\""),
        "{line}"
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    let rows = log_rows(&admin).await;
    assert_eq!(rows.len(), 1, "no extra row: {rows:?}");
    assert_eq!(rows[0].mode, "degraded");
    assert_eq!(parameter(&admin).await, "");
    assert!(second.events("journal_guard_degraded").is_empty());
    // Degraded but effective 'journal_standby' (manual change): cleared again.
    set_standby_names(&admin, "journal_standby").await;
    crate::fixture::await_parameter(&admin, "").await;
    assert_eq!(
        log_rows(&admin).await.len(),
        1,
        "no extra row for the re-clear"
    );
    standby.resume();
    second.kill().await;
    reset().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn crash_between_log_row_and_alter_finishes_the_return() {
    let admin = reset().await;
    // State left by a crash after INSERT degraded and before ALTER SYSTEM.
    exec(&admin, "INSERT INTO journal.durability_log (mode, at, from_lsn) VALUES ('degraded', clock_timestamp(), pg_current_wal_flush_lsn())").await;
    let guard = Guard::on_primary(Build::Plain, Scaled::default()).await;
    let line = guard
        .await_event("journal_guard_reconciled", Duration::ZERO)
        .await;
    assert!(
        line.contains("\"guard_decision\":\"finish_return\""),
        "{line}"
    );
    guard
        .await_event("journal_guard_synchronous", Duration::from_secs(15))
        .await;
    let rows = await_log_len(&admin, 2, Duration::from_secs(2)).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let close = &rows[1];
    assert_eq!(
        (close.mode.as_str(), close.from_lsn.as_deref()),
        ("synchronous", None)
    );
    let (to, caught): (bool, bool) = sqlx::query_as("SELECT to_lsn IS NOT NULL AND caught_up_lsn >= to_lsn AND to_lsn >= (SELECT from_lsn FROM journal.durability_log WHERE mode = 'degraded'), true FROM journal.durability_log WHERE mode = 'synchronous'")
        .fetch_one(&admin)
        .await
        .expect("return row");
    assert!(to && caught);
    assert_eq!(parameter(&admin).await, "journal_standby");
    let (status, _) = guard.stop().await;
    assert!(status.success());
    // A crash between ALTER SYSTEM and reload leaves auto.conf divergent.
    exec(&admin, "ALTER SYSTEM SET synchronous_standby_names = ''").await;
    assert_eq!(auto_conf(&admin).await, "");
    // After the return: a restart reconciles to synchronous, no new rows, and
    // rewrites the decided value: auto.conf equals the effective value again.
    let again = Guard::on_primary(Build::Plain, Scaled::default()).await;
    let line = again
        .await_event("journal_guard_reconciled", Duration::ZERO)
        .await;
    assert!(
        line.contains("\"guard_decision\":\"synchronous\""),
        "{line}"
    );
    assert_eq!(auto_conf(&admin).await, "journal_standby");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(parameter(&admin).await, "journal_standby");
    assert_eq!(log_rows(&admin).await.len(), 2);
    again.kill().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn unlogged_empty_parameter_is_recorded_and_an_unknown_value_exits() {
    let admin = reset().await;
    // '' without a degraded row, allow_degraded on: the missing row, from_lsn unknown.
    set_standby_names(&admin, "").await;
    let guard = Guard::on_primary(Build::Plain, Scaled::default()).await;
    let line = guard
        .await_event("journal_guard_reconciled", Duration::ZERO)
        .await;
    assert!(
        line.contains("\"guard_decision\":\"record_unlogged_degrade\""),
        "{line}"
    );
    let rows = await_log_len(&admin, 1, Duration::from_secs(2)).await;
    assert_eq!(
        (rows[0].mode.as_str(), rows[0].from_lsn.as_deref()),
        ("degraded", None)
    );
    guard.kill().await;
    // Any other value: no change, no row, non-zero exit with a static code.
    exec(&admin, "DELETE FROM journal.durability_log").await;
    set_standby_names(&admin, "FIRST 1 (journal_standby)").await;
    let unknown = Guard::start(Build::Plain, primary_port(), Scaled::default()).await;
    let (status, lines) = unknown.exit(Duration::from_secs(20)).await;
    assert!(!status.success(), "{lines:?}");
    assert!(
        lines
            .last()
            .is_some_and(|line| crate::fixture::is_exit_line(
                line,
                "journal_guard_unknown_standby_names"
            )),
        "{lines:?}"
    );
    assert_eq!(parameter(&admin).await, "FIRST 1 (journal_standby)");
    assert_eq!(log_rows(&admin).await, vec![]);
    reset().await;
    await_sync_standby(&admin).await;
}

/// Value of `synchronous_standby_names` in postgresql.auto.conf (file, not effective).
async fn auto_conf(admin: &sqlx::PgPool) -> String {
    sqlx::query_scalar("SELECT setting FROM pg_file_settings WHERE name = 'synchronous_standby_names' AND sourcefile LIKE '%postgresql.auto.conf' ORDER BY seqno DESC LIMIT 1")
        .fetch_one(admin)
        .await
        .expect("auto.conf")
}
