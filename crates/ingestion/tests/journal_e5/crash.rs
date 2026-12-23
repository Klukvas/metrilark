//! Crash of the maintenance path before and after DROP COMMIT: the catalog
//! decides, the manifest/operation/deadlines stay, the fence is post-recovery.
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{HookPoint, LifecycleTimings, RoundOutcome};
use sqlx::Row;

async fn crash_at(point: HookPoint) -> (Pair, sqlx::PgPool) {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 40, 40).await;
    let (hooks, gate) = gate(point);
    let (lifecycle, _) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let mut lifecycle = lifecycle.with_hooks(hooks);
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let hour = pair.event_hour;
    let task = tokio::spawn(async move {
        let _ = lifecycle.drive(hour).await;
    });
    gate.reached.notified().await;
    task.abort();
    let _ = task.await;
    // The process is gone: its sessions end (an open DROP transaction rolls back).
    terminate_maint(&admin).await;
    drop(gate.release);
    (pair, admin)
}

#[tokio::test]
#[ignore]
async fn crash_before_drop_commit_redoes_drop_with_the_same_manifest() {
    let (pair, admin) = crash_at(HookPoint::BeforeDropCommit).await;
    let before = manifest(&admin, pair.operation_id).await.expect("manifest");
    let exists: bool =
        sqlx::query("SELECT to_regclass('journal_part.dedup_event_key_detaching') IS NOT NULL")
            .fetch_one(&admin)
            .await
            .expect("leaf")
            .get(0);
    assert!(exists, "the uncommitted DROP rolled back");
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    lifecycle.anchor_due(pair.event_hour, before.0);
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    assert!(
        matches!(outcome, RoundOutcome::Complete { .. }),
        "{outcome:?} {:?}",
        codes(&events)
    );
    assert_eq!(
        manifest(&admin, pair.operation_id).await.expect("manifest"),
        before
    );
    let names = phase_names(&admin, pair.operation_id).await;
    assert_eq!(
        names
            .iter()
            .filter(|n| n.as_str() == "captured:pass")
            .count(),
        2,
        "one capture + one native pre-DROP: {names:?}"
    );
    assert_eq!(
        names
            .iter()
            .filter(|n| n.starts_with("drop_committed"))
            .count(),
        1
    );
}

#[tokio::test]
#[ignore]
async fn unknown_drop_commit_uses_catalog_and_post_recovery_fence() {
    let (pair, admin) = crash_at(HookPoint::AfterDropCommit).await;
    let before = manifest(&admin, pair.operation_id).await.expect("manifest");
    assert!(
        !phase_names(&admin, pair.operation_id)
            .await
            .iter()
            .any(|n| n.starts_with("drop_committed")),
        "outcome unknown to the process"
    );
    let gone: bool =
        sqlx::query("SELECT NOT EXISTS (SELECT FROM pg_class WHERE oid = $1::bigint::oid)")
            .bind(pair.event_leaf)
            .fetch_one(&admin)
            .await
            .expect("gone")
            .get(0);
    assert!(gone, "the DROP had committed");
    let flushed_before: String = sqlx::query("SELECT pg_current_wal_flush_lsn()::text")
        .fetch_one(&admin)
        .await
        .expect("lsn")
        .get(0);
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    lifecycle.anchor_due(pair.event_hour, before.0);
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    assert!(
        matches!(outcome, RoundOutcome::Complete { .. }),
        "{outcome:?} {:?}",
        codes(&events)
    );
    let records = phases(&admin, pair.operation_id).await;
    let fence = records
        .iter()
        .find(|r| r.0 == "drop_committed")
        .and_then(|r| r.4.clone())
        .expect("fence");
    let ok: bool = sqlx::query("SELECT $1::pg_lsn >= $2::pg_lsn")
        .bind(&fence)
        .bind(&flushed_before)
        .fetch_one(&admin)
        .await
        .expect("cmp")
        .get(0);
    assert!(
        ok,
        "the fence is taken after recovery: {fence} >= {flushed_before}"
    );
    assert_eq!(
        manifest(&admin, pair.operation_id).await.expect("manifest"),
        before,
        "no capture of the vanished leaves"
    );
}
