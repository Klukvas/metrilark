//! Retries, FINALIZE and restart inside the original absolute budget.
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{
    HookPoint, LifecycleEvent, LifecycleTimings, RoundOutcome,
};
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

/// Holds ACCESS SHARE on the staged event leaf for `hold`, from a separate
/// superuser session; returns once the lock is held.
fn lock_staged(
    admin: PgPool,
    hold: Duration,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(async move {
        let held = Arc::new(Notify::new());
        let signal = held.clone();
        tokio::spawn(async move {
            let mut transaction = admin.begin().await.expect("begin");
            sqlx::query("LOCK TABLE journal_part.dedup_event_key_detaching IN ACCESS SHARE MODE")
                .execute(&mut *transaction)
                .await
                .expect("lock");
            signal.notify_one();
            tokio::time::sleep(hold).await;
            transaction.commit().await.expect("release");
        });
        held.notified().await;
    })
}

fn drop_steps(events: &Events) -> usize {
    events
        .lock()
        .expect("events")
        .iter()
        .filter(|event| matches!(event, LifecycleEvent::RoundStep { step: "drop", .. }))
        .count()
}

#[tokio::test]
#[ignore]
async fn retries_back_off_only_inside_the_original_budget() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 30, 30).await;
    let (lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let holder = admin.clone();
    let once = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::BeforeDrop, move || {
        let first = !once.swap(true, std::sync::atomic::Ordering::SeqCst);
        let holder = holder.clone();
        Box::pin(async move {
            if first {
                lock_staged(holder, Duration::from_secs(3)).await;
            }
        })
    }));
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let before = manifest(&admin, pair.operation_id).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    assert!(
        matches!(outcome, RoundOutcome::Complete { .. }),
        "{outcome:?} {:?}",
        codes(&events)
    );
    assert!(
        drop_steps(&events) >= 2,
        "lock_timeout 1 s, then a backoff retry"
    );
    assert!(before.is_none());
}

/// A scaled round (permille 10: 15 s): the DROP lock is held past the round
/// deadline, so retries stop at the original deadline and the round is an
/// incident; the late DROP still happens, `complete` never.
#[tokio::test]
#[ignore]
async fn round_over_budget_is_incident_never_success() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 20, 20).await;
    let (lifecycle, events) = lifecycle(scaled(10)).await;
    let holder = admin.clone();
    let once = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::BeforeDrop, move || {
        let first = !once.swap(true, std::sync::atomic::Ordering::SeqCst);
        let holder = holder.clone();
        Box::pin(async move {
            if first {
                lock_staged(holder, Duration::from_secs(20)).await;
            }
        })
    }));
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    assert!(matches!(outcome, RoundOutcome::Incident(_)), "{outcome:?}");
    let first = manifest(&admin, pair.operation_id).await.expect("manifest");
    tokio::time::sleep(Duration::from_secs(8)).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive again");
    assert!(matches!(outcome, RoundOutcome::Incident(_)), "{outcome:?}");
    let names = phase_names(&admin, pair.operation_id).await;
    assert!(
        names.contains(&"incident:fail".to_owned())
            && names.contains(&"drop_committed:pass".to_owned()),
        "{names:?}"
    );
    assert!(
        !names.iter().any(|name| name.starts_with("complete")),
        "{names:?}"
    );
    assert_eq!(
        manifest(&admin, pair.operation_id).await.expect("manifest"),
        first,
        "deadlines never renewed"
    );
    assert!(
        incident_reasons(&events)
            .iter()
            .any(|r| *r == "drop_retry_budget" || *r == "round_budget"),
        "{:?}",
        incident_reasons(&events)
    );
}

/// The DETACH session dies mid-wait (pending detach); FINALIZE resumes it in
/// the remaining part of the same absolute window (permille 20: 13.2 s).
#[tokio::test]
#[ignore]
async fn interrupted_detach_finalizes_without_a_new_lease() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 20, 20).await;
    let (lifecycle, events) = lifecycle(scaled(20)).await;
    let killer = admin.clone();
    let once = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::BeforeDetach(0), move || {
        let first = !once.swap(true, std::sync::atomic::Ordering::SeqCst);
        let killer = killer.clone();
        Box::pin(async move {
            if !first {
                return;
            }
            // An old snapshot over the parent makes DETACH CONCURRENTLY wait.
            let reader = killer.clone();
            let started = Arc::new(Notify::new());
            let signal = started.clone();
            tokio::spawn(async move {
                let mut transaction = reader.begin().await.expect("begin");
                sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ").execute(&mut *transaction).await.expect("rr");
                sqlx::query("SELECT count(*) FROM journal.dedup_event_key").execute(&mut *transaction).await.expect("snapshot");
                signal.notify_one();
                tokio::time::sleep(Duration::from_secs(4)).await;
                transaction.commit().await.expect("release");
            });
            started.notified().await;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = 'journal_maint' AND query LIKE 'ALTER TABLE journal.dedup_event_key DETACH%'")
                    .execute(&killer)
                    .await
                    .expect("terminate detach session");
            });
        })
    }));
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    let steps: Vec<&str> = events
        .lock()
        .expect("events")
        .iter()
        .filter_map(|event| match event {
            LifecycleEvent::RoundStep { step, .. } => Some(*step),
            _ => None,
        })
        .collect();
    assert!(
        steps.contains(&"finalize_event"),
        "{steps:?} {outcome:?} {:?}",
        incident_reasons(&events)
    );
    assert!(
        matches!(outcome, RoundOutcome::Complete { .. }),
        "{outcome:?} {steps:?}"
    );
    let (captured_at, event_deadline, ..) =
        manifest(&admin, pair.operation_id).await.expect("manifest");
    assert_eq!(
        event_deadline - captured_at,
        chrono::Duration::minutes(11),
        "manifest deadline is the original absolute end"
    );
}

/// A crash between the two DETACHes; a new process continues the same
/// manifest, operation and deadlines (no second capture).
#[tokio::test]
#[ignore]
async fn restart_keeps_manifest_operation_and_deadlines() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 20, 20).await;
    let (hooks, gate) = gate(HookPoint::BeforeDetach(1));
    let (lifecycle, _) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let mut lifecycle = lifecycle.with_hooks(hooks);
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let hour = pair.event_hour;
    let task = tokio::spawn(async move {
        let _ = lifecycle.drive(hour).await;
    });
    gate.reached.notified().await;
    let before = manifest(&admin, pair.operation_id)
        .await
        .expect("captured before the crash");
    task.abort();
    let _ = task.await;
    terminate_maint(&admin).await;
    let (mut restarted, events) = crate::support::lifecycle(LifecycleTimings::PRODUCTION).await;
    restarted.anchor_due(pair.event_hour, before.0);
    let outcome = restarted.drive(pair.event_hour).await.expect("drive");
    assert!(
        matches!(outcome, RoundOutcome::Complete { .. }),
        "{outcome:?} {:?}",
        codes(&events)
    );
    assert_eq!(
        manifest(&admin, pair.operation_id).await.expect("manifest"),
        before
    );
    let captured = phases(&admin, pair.operation_id)
        .await
        .into_iter()
        .filter(|p| p.0 == "captured" && p.3.is_none())
        .count();
    assert_eq!(captured, 1, "no second capture");
    drop(gate.release);
}
