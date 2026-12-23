//! Checkpoints are only observed (pg_stat_checkpointer): no CHECKPOINT, no
//! pg_checkpoint, no change of checkpoint_timeout. The zero tombstones of the
//! primary disappear at the next natural checkpoint; the tombstone receipt
//! records it. Overdue (> 2 x checkpoint_timeout) is a 4-08 signal.
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{LifecycleTimings, RoundOutcome};
use std::time::{Duration, Instant};

#[tokio::test]
#[ignore]
async fn checkpoint_is_only_observed() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 100, 100).await;
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    assert!(
        matches!(
            lifecycle.drive(pair.event_hour).await.expect("drive"),
            RoundOutcome::Complete { .. }
        ),
        "{:?}",
        codes(&events)
    );
    let first = lifecycle
        .observe_tombstones(pair.operation_id)
        .await
        .expect("observe");
    assert!(first.present > 0, "zero tombstones right after COMMIT");
    assert!(!first.overdue, "not overdue right after COMMIT");
    let timeout = first.checkpoint_timeout_s;
    // A timed checkpoint fires at most checkpoint_timeout after the previous
    // one; the first may be skipped when no WAL was written since, so the
    // bound is two periods plus slack (the overdue threshold itself).
    let limit = Duration::from_secs(u64::try_from(2 * timeout + 60).expect("timeout"));
    let started = Instant::now();
    let mut saw_overdue = false;
    let state = loop {
        let state = lifecycle
            .observe_tombstones(pair.operation_id)
            .await
            .expect("observe");
        saw_overdue |= state.overdue;
        if state.present == 0 && state.checkpoints_done > first.checkpoints_done {
            break state;
        }
        assert!(
            started.elapsed() < limit,
            "no natural checkpoint within {limit:?} (checkpoint_timeout {timeout} s): {state:?}"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    assert!(!state.overdue);
    for path in inventory_paths_main0(&admin, pair.operation_id).await {
        assert!(stat(&primary_container(), &path).is_none(), "{path}");
    }
    let (code, stdout, stderr) = run_actor(
        &primary_container(),
        "postgres",
        pair.operation_id,
        "tombstone",
    );
    assert_eq!(code, 0, "{stderr}");
    let receipt: serde_json::Value = serde_json::from_slice(&stdout).expect("receipt");
    assert_eq!(receipt["code"], "tombstones_gone");
    assert!(receipt["checkpoint"]["num_timed"].as_i64().is_some());
    report(&format!(
        "journal-e5-timing: zero tombstones gone after a natural checkpoint in {} s (checkpoint_timeout {timeout} s; overdue > 2 x timeout emits journal_readback_tombstone_overdue; observed overdue: {saw_overdue})",
        started.elapsed().as_secs()
    ));
    assert_eq!(
        codes(&events).contains(&"journal_readback_tombstone_overdue"),
        saw_overdue
    );
}

async fn inventory_paths_main0(admin: &sqlx::PgPool, operation_id: uuid::Uuid) -> Vec<String> {
    inventory(admin, operation_id)
        .await
        .into_iter()
        .filter(|i| i.2 == "main" && i.3 == 0)
        .map(|i| i.0)
        .collect()
}
