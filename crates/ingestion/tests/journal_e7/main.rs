//! E7 (2-01 S7) on the E3 two-node fixture. Every test is `#[ignore]` and is
//! run only by `scripts/ci/journal_e7.py`. H comes from `bootstrap_dataset`
//! and `commit_processing`; the tests do not write `processing_highwater`.
mod fixture;

use crate::fixture::World;
use chrono::{DateTime, Utc};
use metrilark_ingestion::journal_cleanup::{CleanupEvent, CleanupLimits};
use std::time::Duration;

fn short(retention_secs: u64, bytes: i64) -> CleanupLimits {
    CleanupLimits::with_test_overrides(Duration::from_secs(retention_secs), bytes).expect("limits")
}

async fn deny(world: &World, hour: DateTime<Utc>, reason: &str) {
    let before = world.event_count().await;
    for glass in [false, true] {
        let outcome = world
            .delete(hour, glass)
            .await
            .unwrap_or_else(|error| panic!("delete break_glass={glass}: {error}"));
        assert_eq!(outcome.verdict, reason, "break_glass={glass}");
        assert_eq!(outcome.deleted, 0, "break_glass={glass}");
    }
    assert_eq!(world.event_count().await, before, "rows stayed");
}

#[tokio::test]
#[ignore]
async fn bottom_from_bootstrap_denies_cleanup() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.create_event_hour(hour).await;
    world.insert_events(hour, 1).await;
    world.bound_at_row().await;
    deny(&world, hour, "bottom").await;
    assert!(world.event_count().await >= 1, "bootstrap H stays bottom");
}

#[tokio::test]
#[ignore]
async fn unknown_from_commit_processing_denies_cleanup() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.prepare_processed(hour, 1).await;
    world.mark_unknown().await;
    deny(&world, hour, "unknown").await;
}

#[tokio::test]
#[ignore]
async fn missing_edge_denies_cleanup() {
    let world = broken("missing").await;
    deny(&world.0, world.1, "missing").await;
}

#[tokio::test]
#[ignore]
async fn sibling_edge_denies_cleanup() {
    let world = broken("sibling").await;
    deny(&world.0, world.1, "sibling").await;
}

#[tokio::test]
#[ignore]
async fn cycle_denies_cleanup() {
    let world = broken("cycle").await;
    deny(&world.0, world.1, "cycle").await;
}

#[tokio::test]
#[ignore]
async fn ambiguous_edge_denies_cleanup() {
    let world = broken("ambiguous").await;
    deny(&world.0, world.1, "ambiguous").await;
}

#[tokio::test]
#[ignore]
async fn corrupt_digest_denies_cleanup() {
    let world = broken("corrupt").await;
    deny(&world.0, world.1, "corrupt").await;
}

#[tokio::test]
#[ignore]
async fn receipt_mismatch_denies_cleanup() {
    let world = broken("receipt_mismatch").await;
    deny(&world.0, world.1, "receipt_mismatch").await;
}

#[tokio::test]
#[ignore]
async fn missing_bound_and_other_epoch_deny_cleanup() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.prepare_processed(hour, 1).await;
    world.clear_bounds().await;
    deny(&world, hour, "missing_bound").await;
    world.history_other_epoch().await;
    deny(&world, hour, "missing_bound").await;
}

#[tokio::test]
#[ignore]
async fn ledger_history_younger_than_15_min_denies_cleanup() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.prepare_processed(hour, 1).await;
    world.history_age("1 minute").await;
    deny(&world, hour, "ledger_young").await;
}

#[tokio::test]
#[ignore]
async fn lagging_ledger_keeps_the_later_row() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.prepare_processed(hour, 2).await;
    world.rewind_ledger_behind_cursor().await;
    let outcome = world.delete(hour, false).await.expect("delete");
    assert_eq!(outcome.verdict, "above_bound");
    assert_eq!(outcome.deleted, 0);
    assert_eq!(world.event_count().await, 2, "ledger behind the rows");
    let glass = world.delete(hour, true).await.expect("break-glass");
    assert_eq!(glass.verdict, "above_bound");
    assert_eq!(world.event_count().await, 2);
}

#[tokio::test]
#[ignore]
async fn break_glass_does_not_bypass_pause_or_bottom() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.create_event_hour(hour).await;
    world.insert_events(hour, 1).await;
    world.bound_at_row().await;
    world.pause_for("7 hours").await;
    let paused = world.delete(hour, true).await.expect("paused break-glass");
    assert_eq!(paused.verdict, "paused");
    assert_eq!(world.event_count().await, 1);
    world.unpause_for_test_only().await;
    let bottom = world.delete(hour, true).await.expect("bottom break-glass");
    assert_eq!(bottom.verdict, "bottom");
    assert_eq!(world.event_count().await, 1);
}

#[tokio::test]
#[ignore]
async fn pause_blocks_destruction_and_still_creates_a_forward_hour() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.prepare_processed(hour, 1).await;
    world.bound_at_row().await;
    world.pause_for("7 hours").await;
    let cleaner = world
        .cleaner(short(1800, CleanupLimits::ACCOUNTED_BYTES))
        .await;
    let events = cleaner.tick().await.expect("tick");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CleanupEvent::ForwardPartition { .. })),
        "forward leaf while paused: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CleanupEvent::PauseAged { .. })),
        "pause older than 6h: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, CleanupEvent::Dropped { .. })),
        "no drop while paused: {events:?}"
    );
    assert!(world.forward_leaf_exists().await, "partition was created");
    assert_eq!(world.event_count().await, 1, "row stayed");
    world.pause_for("25 hours").await;
    let page = cleaner.tick().await.expect("page tick");
    assert!(
        page.iter()
            .any(|event| matches!(event, CleanupEvent::PausePage { .. })),
        "pause older than 24h: {page:?}"
    );
}

#[tokio::test]
#[ignore]
async fn two_forks_allow_a_bounded_delete() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.prepare_processed(hour, 1).await;
    world.fork().await;
    world.fork().await;
    let before = world.highwater().await;
    world.retarget_bounds_to_current_meta().await;
    let outcome = world.delete(hour, false).await.expect("delete");
    assert_eq!(outcome.verdict, "ok");
    assert_eq!(outcome.deleted, 1);
    assert_eq!(world.event_count().await, 0);
    assert_eq!(world.highwater().await, before, "cleanup does not write H");
}

#[tokio::test]
#[ignore]
async fn restore_floor_above_h_blocks_until_h_catches_up() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.prepare_processed_prefix(hour, 110, 90).await;
    world.restore_floor_at_last_row().await;
    let kept = world.delete(hour, false).await.expect("purge under H");
    assert_ne!(kept.verdict, "bottom");
    assert!(
        world.max_seq().await == 110,
        "seq 110 stayed, deleted {}",
        kept.deleted
    );
    assert_eq!(
        world.cursor_seq().await,
        110,
        "next capture still sees S110"
    );
    world.advance_to_max_seq().await;
    let outcome = world.delete(hour, false).await.expect("purge after H");
    assert_eq!(outcome.verdict, "ok");
    assert_eq!(world.max_seq().await, 0, "110 is gone once H covers it");
}

#[tokio::test]
#[ignore]
async fn maint_does_not_write_highwater() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.prepare_processed(hour, 1).await;
    world.bound_at_row().await;
    let before = world.highwater().await;
    let _ = world.delete(hour, false).await.expect("delete");
    assert_eq!(world.highwater().await, before);
    let error = world.maint_update_highwater().await.expect("error");
    assert!(
        error.contains("permission denied"),
        "maint UPDATE on H: {error}"
    );
}

#[tokio::test]
#[ignore]
async fn purge_does_not_delete_quota_usage() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.prepare_processed(hour, 1).await;
    world.bound_at_row().await;
    world.insert_quota(hour).await;
    let outcome = world.delete(hour, false).await.expect("purge");
    assert_eq!(outcome.verdict, "ok");
    assert_eq!(world.quota_count().await, 1, "quota_usage stays for 2-03");
}

#[tokio::test]
#[ignore]
async fn aged_hour_drops_and_the_byte_path_is_a_replay_reduction() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.prepare_processed(hour, 1).await;
    world.bound_at_row().await;
    let before = world.highwater().await;
    let age = world
        .cleaner(short(1800, CleanupLimits::ACCOUNTED_BYTES))
        .await;
    let events = age.tick().await.expect("age drop");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CleanupEvent::Dropped { replay: false, .. })),
        "72h-style drop via the shortened hook: {events:?}"
    );
    assert!(!world.hour_leaf_exists(hour).await, "hour leaf is gone");
    assert_eq!(world.highwater().await, before, "drop does not write H");

    let again = World::open().await;
    let young = again.closed_but_young_hour().await;
    again.prepare_processed(young, 1).await;
    again.bound_at_row().await;
    let replay = again.cleaner(short(3 * 60 * 60, 1)).await;
    let events = replay.tick().await.expect("replay drop");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CleanupEvent::Dropped { replay: true, .. })),
        "8 GiB-style drop via a 1-byte hook: {events:?}"
    );
}

fn dropped(events: &[CleanupEvent]) -> bool {
    events
        .iter()
        .any(|event| matches!(event, CleanupEvent::Dropped { .. }))
}

/// The audit of `journal.readback_capture` beside the leaf a real cleanup
/// leaves under its staged name: after a session that died in DETACH, after
/// a refused `cleanup_drop_staged`, under a pause, and once the leaf is gone.
/// A round of the lifecycle must be able to capture in each of them.
#[tokio::test]
#[ignore]
async fn readback_audit_passes_beside_the_staged_leaf_of_the_cleanup() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.prepare_processed(hour, 1).await;
    world.bound_at_row().await;
    assert_eq!(world.capture_refusal().await, "MR004", "no staged leaf");

    let reader = world.event_reader().await;
    let dying = world
        .cleaner(short(1800, CleanupLimits::ACCOUNTED_BYTES))
        .await;
    let pass = tokio::spawn(async move { dying.tick().await });
    world.terminate_waiting_detach().await;
    let ended = pass.await.expect("cleanup task");
    assert!(ended.is_err(), "the session ended in DETACH: {ended:?}");
    reader.rollback().await.expect("reader");
    assert_eq!(world.staged_leaf().await, "pending");
    assert_eq!(world.capture_refusal().await, "MR004", "DETACH pending");

    // The product limits no longer select the hour: FINALIZE, then the drop is refused.
    let refused = world
        .cleaner(CleanupLimits::PRODUCTION)
        .await
        .tick()
        .await
        .expect("refused drop");
    assert!(
        !dropped(&refused)
            && refused
                .iter()
                .any(|event| matches!(event, CleanupEvent::Denied { .. })),
        "{refused:?}"
    );
    assert_eq!(world.staged_leaf().await, "detached");
    assert_eq!(world.capture_refusal().await, "MR004", "drop refused");

    world.pause_for("1 hour").await;
    let short_limits = short(1800, CleanupLimits::ACCOUNTED_BYTES);
    let paused = world.cleaner(short_limits).await.tick().await;
    let paused = paused.expect("paused pass");
    assert!(!dropped(&paused), "{paused:?}");
    assert_eq!(world.staged_leaf().await, "detached");
    assert_eq!(world.capture_refusal().await, "MR004", "paused");
    world.unpause_for_test_only().await;

    let resumed = world.cleaner(short_limits).await.tick().await;
    let resumed = resumed.expect("drop");
    assert!(dropped(&resumed), "{resumed:?}");
    assert_eq!(world.staged_leaf().await, "gone");
    assert_eq!(world.capture_refusal().await, "MR004", "dropped");
}

#[tokio::test]
#[ignore]
async fn count_reads_one_hour_and_sql_rejects_a_raised_ceiling() {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.create_event_hour(hour).await;
    world.insert_events(hour, 3).await;
    let other = hour - chrono::TimeDelta::hours(1);
    world.create_event_hour(other).await;
    world.insert_events(other, 2).await;
    assert_eq!(world.count(hour).await, 3);
    assert_eq!(world.count(other).await, 2);
    let error = world.candidate_above_ceiling().await;
    assert!(
        error.contains("product ceiling"),
        "raised limit must fail: {error}"
    );
}

#[tokio::test]
#[ignore]
async fn product_limits_stay_at_the_ceiling() {
    assert_eq!(CleanupLimits::PRODUCTION.retention_seconds(), 72 * 60 * 60);
    assert_eq!(
        CleanupLimits::PRODUCTION.accounted_bytes(),
        8 * 1024 * 1024 * 1024
    );
    assert!(CleanupLimits::with_test_overrides(Duration::ZERO, 1).is_err());
    assert!(CleanupLimits::with_test_overrides(Duration::from_secs(72 * 60 * 60 + 1), 1).is_err());
    assert!(
        CleanupLimits::with_test_overrides(
            Duration::from_secs(60),
            CleanupLimits::ACCOUNTED_BYTES + 1
        )
        .is_err()
    );
}

async fn broken(kind: &str) -> (World, DateTime<Utc>) {
    let world = World::open().await;
    let hour = world.old_hour().await;
    world.prepare_processed(hour, 1).await;
    world.fork().await;
    world.break_chain(kind).await;
    world.retarget_bounds_to_current_meta().await;
    (world, hour)
}
