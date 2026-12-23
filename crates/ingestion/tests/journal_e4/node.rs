//! Standby node, durability_log retention and the product timings of a build
//! without `test-hooks`.
use crate::fixture::{
    Build, Guard, Scaled, exec, field, log_rows, parameter, primary_port, reset, standby_port,
};
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn guard_on_the_standby_changes_and_writes_nothing() {
    let admin = reset().await;
    let mut guard = Guard::start(Build::Plain, standby_port(), Scaled::default()).await;
    guard
        .await_event("journal_guard_standby_node", Duration::from_secs(20))
        .await;
    assert!(
        guard.alive_after(Duration::from_secs(4)).await,
        "passive, not exiting"
    );
    let writes: i64 = sqlx::query_scalar("SELECT (SELECT count(*) FROM journal.durability_log) + (SELECT count(*) FROM journal.guard_disk)")
        .fetch_one(&admin)
        .await
        .expect("rows");
    assert_eq!(writes, 0, "no log row, no heartbeat from the standby node");
    assert_eq!(parameter(&admin).await, "journal_standby");
    for code in [
        "journal_guard_reconciled",
        "journal_guard_degraded",
        "journal_guard_terminated",
    ] {
        assert!(guard.events(code).is_empty(), "{code}");
    }
    let (status, lines) = guard.stop().await;
    assert!(status.success(), "{lines:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn retention_deletes_rows_older_than_thirteen_months_but_never_the_last() {
    let admin = reset().await;
    exec(
        &admin,
        "INSERT INTO journal.durability_log (mode, at, from_lsn, to_lsn, caught_up_lsn) VALUES \
        ('degraded', clock_timestamp() - interval '15 months', '0/10', NULL, NULL), \
        ('synchronous', clock_timestamp() - interval '14 months', NULL, '0/20', '0/20'), \
        ('degraded', clock_timestamp() - interval '13 months 2 days', NULL, NULL, NULL), \
        ('synchronous', clock_timestamp() - interval '13 months 1 day', NULL, '0/40', '0/48')",
    )
    .await;
    let guard = Guard::on_primary(Build::Plain, Scaled::default()).await;
    let line = guard
        .await_event("journal_guard_retention_deleted", Duration::from_secs(5))
        .await;
    assert!(line.contains("\"guard_rows\":3"), "{line}");
    let rows = log_rows(&admin).await;
    assert_eq!(
        rows.len(),
        1,
        "the last row stays even when older: {rows:?}"
    );
    assert_eq!(
        (rows[0].mode.as_str(), rows[0].to_lsn.as_deref()),
        ("synchronous", Some("0/40"))
    );
    // A newer row (12 months, kept) makes the old one deletable at last.
    exec(&admin, "INSERT INTO journal.durability_log (mode, at, to_lsn, caught_up_lsn) VALUES ('synchronous', clock_timestamp() - interval '12 months', '0/50', '0/50')").await;
    guard.kill().await;
    let again = Guard::on_primary(Build::Plain, Scaled::default()).await;
    let line = again
        .await_event("journal_guard_retention_deleted", Duration::from_secs(5))
        .await;
    assert!(line.contains("\"guard_rows\":1"), "{line}");
    let rows = log_rows(&admin).await;
    assert_eq!(
        rows.iter().map(|r| r.to_lsn.as_deref()).collect::<Vec<_>>(),
        [Some("0/50")]
    );
    again.kill().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn build_without_test_hooks_ignores_scaled_timings() {
    reset().await;
    let scaled = Scaled {
        return_streak_ms: Some(1_000),
        return_spacing_ms: Some(1_000),
        sampler_xact_ms: Some(1_000),
    };
    let plain = Guard::start(Build::Plain, primary_port(), scaled).await;
    let line = plain
        .await_event("journal_guard_started", Duration::from_secs(10))
        .await;
    for (key, millis) in [
        ("guard_tick_ms", 1000),
        ("guard_entry_ms", 10000),
        ("guard_syncrep_entry_ms", 10000),
        ("guard_return_streak_ms", 60000),
        ("guard_return_spacing_ms", 300000),
        ("guard_reaper_xact_ms", 20000),
        ("guard_sampler_xact_ms", 660000),
    ] {
        assert_eq!(field(&line, key), millis, "{key} in {line}");
    }
    plain.kill().await;
    // Positive control: the hooks build does read them (never entry/reaper).
    let hooks = Guard::start(Build::Hooks, primary_port(), scaled).await;
    let line = hooks
        .await_event("journal_guard_started", Duration::from_secs(10))
        .await;
    assert!(
        field(&line, "guard_return_streak_ms") == 1000
            && field(&line, "guard_sampler_xact_ms") == 1000,
        "{line}"
    );
    assert!(
        field(&line, "guard_entry_ms") == 10000 && field(&line, "guard_reaper_xact_ms") == 20000,
        "{line}"
    );
    hooks.kill().await;
    // G-26: the hooks build refuses production and an unset environment;
    // the plain build starts in production.
    for (deploy_env, code) in [
        ("production", "journal_guard_production_refused"),
        ("", "journal_guard_environment_required"),
    ] {
        let refused =
            Guard::start_in(Build::Hooks, primary_port(), Scaled::default(), deploy_env).await;
        let (status, lines) = refused.exit(Duration::from_secs(10)).await;
        assert!(!status.success(), "{lines:?}");
        assert!(
            lines
                .last()
                .is_some_and(|line| crate::fixture::is_exit_line(line, code)),
            "{deploy_env:?}: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .all(|line| !line.contains("journal_guard_started")),
            "refused before start"
        );
    }
    let production = Guard::start_in(
        Build::Plain,
        primary_port(),
        Scaled::default(),
        "production",
    )
    .await;
    production
        .await_event("journal_guard_reconciled", Duration::from_secs(10))
        .await;
    production.kill().await;
}
