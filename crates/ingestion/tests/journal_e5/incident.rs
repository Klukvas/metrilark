//! Orphan files, unlink warnings, incomplete inventory and pause: incident,
//! no DROP on an unknown outcome, no `complete`, deadlines unchanged.
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{HookPoint, LifecycleTimings, RoundOutcome};
use sqlx::Row;
use std::time::Duration;

async fn heap_path(admin: &sqlx::PgPool, operation_id: uuid::Uuid) -> String {
    inventory(admin, operation_id)
        .await
        .into_iter()
        .find(|i| i.1 == "heap" && i.2 == "main")
        .expect("heap")
        .0
}

#[tokio::test]
#[ignore]
async fn orphan_nonzero_file_is_incident() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 30, 30).await;
    let (admin2, op) = (admin.clone(), pair.operation_id);
    let (lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::AfterDropCommit, move || {
        let admin2 = admin2.clone();
        Box::pin(async move {
            let path = format!("{PGDATA}/{}.1", heap_path(&admin2, op).await);
            let out = exec(
                &primary_container(),
                "postgres",
                &["sh", "-c", &format!("printf orphan > {path}")],
            );
            assert!(out.status.success());
        })
    }));
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    assert!(matches!(outcome, RoundOutcome::Incident(_)), "{outcome:?}");
    assert!(incident_reasons(&events).contains(&"native_witness_failed"));
    let path = format!("{PGDATA}/{}.1", heap_path(&admin, pair.operation_id).await);
    exec(&primary_container(), "postgres", &["rm", "-f", &path]);
    assert!(
        !phase_names(&admin, pair.operation_id)
            .await
            .iter()
            .any(|n| n.starts_with("complete"))
    );
}

#[tokio::test]
#[ignore]
async fn unlink_warning_is_incident() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 300, 30).await;
    let database: i64 =
        sqlx::query("SELECT oid::bigint FROM pg_database WHERE datname = current_database()")
            .fetch_one(&admin)
            .await
            .expect("db")
            .get(0);
    let base = format!("{PGDATA}/base/{database}");
    let (locked, unlocked) = (base.clone(), base.clone());
    let hooks =
        metrilark_ingestion::journal_lifecycle::Hooks::new(std::sync::Arc::new(move |point| {
            let (locked, unlocked) = (locked.clone(), unlocked.clone());
            Box::pin(async move {
                match point {
                    HookPoint::BeforeDropCommit => assert!(
                        exec(
                            &primary_container(),
                            "postgres",
                            &["chmod", "0500", &locked]
                        )
                        .status
                        .success()
                    ),
                    HookPoint::AfterDropCommit => assert!(
                        exec(
                            &primary_container(),
                            "postgres",
                            &["chmod", "0700", &unlocked]
                        )
                        .status
                        .success()
                    ),
                    _ => {}
                }
            })
        }));
    let (lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let mut lifecycle = lifecycle.with_hooks(hooks);
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    exec(&primary_container(), "postgres", &["chmod", "0700", &base]);
    assert!(
        matches!(outcome, RoundOutcome::Incident(_)),
        "{outcome:?} {:?}",
        codes(&events)
    );
    let logs = docker(&["logs", "--tail", "200", &primary_container()]);
    let text = String::from_utf8_lossy(&logs.stderr);
    assert!(
        text.contains("could not remove file") || text.contains("could not unlink"),
        "WARNING in the server log"
    );
    // DROP could not unlink these files (the directory was mode 0500). The
    // checkpointer still has them queued. Remove them only after that queue
    // is absorbed: an earlier rm makes the next timed checkpoint PANIC on
    // fsync ENOENT and abort the postmaster.
    sqlx::raw_sql(sqlx::AssertSqlSafe("CHECKPOINT".to_owned()))
        .execute(&admin)
        .await
        .expect("absorb pending fsyncs");
    for (path, ..) in inventory(&admin, pair.operation_id).await {
        exec(
            &primary_container(),
            "postgres",
            &["rm", "-f", &format!("{PGDATA}/{path}")],
        );
    }
}

#[tokio::test]
#[ignore]
async fn empty_or_incomplete_inventory_is_incident() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 20, 20).await;
    let (admin2, op) = (admin.clone(), pair.operation_id);
    let (lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::BeforeDetach(0), move || {
        let admin2 = admin2.clone();
        Box::pin(async move {
            sqlx::query("DELETE FROM journal.readback_inventory WHERE operation_id = $1 AND relation_kind = 'toast'")
                .bind(op)
                .execute(&admin2)
                .await
                .expect("drop TOAST rows from the inventory");
        })
    }));
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    assert!(
        matches!(outcome, RoundOutcome::Incident("actor_identity")),
        "{outcome:?} {:?}",
        incident_reasons(&events)
    );
    let present: bool =
        sqlx::query("SELECT to_regclass('journal_part.dedup_event_key_detaching') IS NOT NULL")
            .fetch_one(&admin)
            .await
            .expect("leaf")
            .get(0);
    assert!(present, "no DROP on an incomplete inventory");
    cleanup_staged(&admin).await;
}

#[tokio::test]
#[ignore]
async fn pause_never_drops_and_keeps_deadlines() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 20, 20).await;
    let pause = "UPDATE journal.journal_meta SET maint_paused_at = clock_timestamp(), maint_pause_reason = 'e5'";
    let resume =
        "UPDATE journal.journal_meta SET maint_paused_at = NULL, maint_pause_reason = NULL";
    sqlx::query(pause).execute(&admin).await.expect("pause");
    let (mut lifecycle, events) = lifecycle(scaled(10)).await;
    let due = anchor_now(&mut lifecycle, &admin, &pair).await;
    assert_eq!(
        lifecycle.drive(pair.event_hour).await.expect("drive"),
        RoundOutcome::Paused
    );
    assert!(
        manifest(&admin, pair.operation_id).await.is_none(),
        "nothing captured while paused"
    );
    // Capture, then pause again before the first DETACH.
    sqlx::query(resume).execute(&admin).await.expect("resume");
    lifecycle.shutdown().await;
    let (hooks, gate) = gate(HookPoint::BeforeDetach(0));
    let (lifecycle_b, _) = crate::support::lifecycle(scaled(10)).await;
    let mut lifecycle_b = lifecycle_b.with_hooks(hooks);
    lifecycle_b.anchor_due(pair.event_hour, due);
    let hour = pair.event_hour;
    let task = tokio::spawn(async move {
        let _ = lifecycle_b.drive(hour).await;
    });
    gate.reached.notified().await;
    task.abort();
    let _ = task.await;
    terminate_maint(&admin).await;
    sqlx::query(pause).execute(&admin).await.expect("pause");
    let first = manifest(&admin, pair.operation_id).await.expect("captured");
    let (mut paused, paused_events) = crate::support::lifecycle(scaled(10)).await;
    paused.anchor_due(pair.event_hour, due);
    // Past the scaled round (15 s): the deadline is not extended by the pause.
    tokio::time::sleep(Duration::from_secs(16)).await;
    assert_eq!(
        paused.drive(pair.event_hour).await.expect("drive"),
        RoundOutcome::Paused
    );
    let attached: bool =
        sqlx::query("SELECT EXISTS (SELECT FROM pg_inherits WHERE inhrelid = $1::bigint::oid)")
            .bind(pair.event_leaf)
            .fetch_one(&admin)
            .await
            .expect("leaf")
            .get(0);
    assert!(attached, "no DETACH and no DROP under the pause");
    assert!(
        incident_reasons(&paused_events).contains(&"round_budget"),
        "{:?}",
        incident_reasons(&paused_events)
    );
    sqlx::query(resume).execute(&admin).await.expect("resume");
    let outcome = paused
        .drive(pair.event_hour)
        .await
        .expect("drive after resume");
    assert!(
        matches!(
            outcome,
            RoundOutcome::Incident(_) | RoundOutcome::Unfinished(_)
        ),
        "{outcome:?}"
    );
    assert!(
        !phase_names(&admin, pair.operation_id)
            .await
            .iter()
            .any(|n| n.starts_with("complete"))
    );
    assert_eq!(
        manifest(&admin, pair.operation_id).await.expect("manifest"),
        first
    );
    drop(events);
    cleanup_staged(&admin).await;
}
