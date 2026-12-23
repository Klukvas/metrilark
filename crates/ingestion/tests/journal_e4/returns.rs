//! Return to synchronous mode: streak, spacing, lag bound (hooks build with
//! scaled return bounds; the 60 s / 5 min product values are unit-tested).
use crate::fixture::{Build, Guard, Scaled, await_log_len, exec, log_rows, parameter, reset};
use crate::support::{Standby, env};
use sqlx::PgPool;
use std::process::Command;
use std::time::Duration;
use tokio::time::Instant;

const STREAK_MS: u64 = 3_000;

async fn degraded(guard: &Guard, admin: &PgPool) -> Instant {
    let standby = Standby::stop();
    guard
        .await_event("journal_guard_degraded", Duration::from_secs(14))
        .await;
    let entered = Instant::now();
    crate::fixture::await_parameter(admin, "").await;
    drop(standby); // Starts the standby again (streaming, asynchronous).
    entered
}

async fn standby_streaming(admin: &PgPool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let streaming: bool = sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_stat_replication WHERE application_name = 'journal_standby' AND state = 'streaming')")
            .fetch_one(admin)
            .await
            .expect("replication");
        if streaming {
            return;
        }
        assert!(Instant::now() < deadline, "standby never streamed again");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn return_after_streak_and_spacing_logs_to_and_caught_up_lsn() {
    let admin = reset().await;
    let spacing = Duration::from_secs(20);
    let scaled = Scaled {
        return_streak_ms: Some(STREAK_MS),
        return_spacing_ms: Some(20_000),
        ..Scaled::default()
    };
    let guard = Guard::on_primary(Build::Hooks, scaled).await;
    let entered = degraded(&guard, &admin).await;
    standby_streaming(&admin).await;
    // Streak long satisfied, spacing not: no return before 20 s after entry.
    tokio::time::sleep(
        (entered + spacing - Duration::from_secs(3)).saturating_duration_since(Instant::now()),
    )
    .await;
    assert!(
        guard.events("journal_guard_return_started").is_empty(),
        "spacing"
    );
    assert_eq!(parameter(&admin).await, "");
    let line = guard
        .await_event("journal_guard_synchronous", Duration::from_secs(20))
        .await;
    assert!(entered.elapsed() >= spacing, "{line}");
    let rows = await_log_len(&admin, 2, Duration::from_secs(2)).await;
    assert_eq!(
        rows.iter().map(|r| r.mode.as_str()).collect::<Vec<_>>(),
        ["degraded", "synchronous"]
    );
    let closed: bool = sqlx::query_scalar("SELECT caught_up_lsn >= to_lsn AND to_lsn > (SELECT from_lsn FROM journal.durability_log WHERE mode = 'degraded') AND from_lsn IS NULL FROM journal.durability_log WHERE mode = 'synchronous'")
        .fetch_one(&admin)
        .await
        .expect("return row");
    assert!(closed, "{rows:?}");
    assert_eq!(parameter(&admin).await, "journal_standby");
    crate::support::await_sync_standby(&admin).await;
    guard.kill().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn lag_of_sixteen_mebibytes_blocks_the_return() {
    let admin = reset().await;
    // Streak 6 s: the standby is paused well within it once it streams again.
    let scaled = Scaled {
        return_streak_ms: Some(6_000),
        return_spacing_ms: Some(STREAK_MS),
        ..Scaled::default()
    };
    let guard = Guard::on_primary(Build::Hooks, scaled).await;
    degraded(&guard, &admin).await;
    standby_streaming(&admin).await;
    // Paused: the walsender stays `streaming`, the flush stops; 24 MiB of WAL.
    let container = env("METRILARK_E3_STANDBY_CONTAINER");
    docker(&["pause", &container]);
    exec(&admin, "SELECT pg_logical_emit_message(false, 'e4', repeat('x', 1048576)) FROM generate_series(1, 24)").await;
    let lag: (bool, i64) = sqlx::query_as("SELECT state = 'streaming', pg_wal_lsn_diff(pg_current_wal_lsn(), flush_lsn)::bigint FROM pg_stat_replication WHERE application_name = 'journal_standby'")
        .fetch_one(&admin)
        .await
        .expect("lag");
    assert!(lag.0 && lag.1 >= 16 * 1024 * 1024, "{lag:?}");
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(
        guard.events("journal_guard_return_started").is_empty(),
        "lag ≥ 16 MiB"
    );
    assert_eq!(log_rows(&admin).await.len(), 1);
    docker(&["unpause", &container]);
    guard
        .await_event("journal_guard_synchronous", Duration::from_secs(30))
        .await;
    assert_eq!(log_rows(&admin).await.len(), 2);
    guard.kill().await;
    reset().await;
}

fn docker(args: &[&str]) {
    let status = Command::new("docker")
        .args(args)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("docker");
    assert!(status.success(), "docker {args:?}");
}
