//! 2-31: forward leaves never depend on rounds, also not on a leaf of the
//! same parent that a stopped round left mid-detach: pending
//! (`inhdetachpending`, an interrupted DETACH CONCURRENTLY) or detached and
//! not yet dropped. The round is stopped by `maint_paused_at` (no DETACH and
//! no DROP while it is set); production timings keep every budget far ahead.
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{
    HookPoint, Lifecycle, LifecycleTimings, RoundOutcome,
};
use sqlx::{PgPool, Postgres, Transaction};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;

const PAUSE: &str = "UPDATE journal.journal_meta SET maint_paused_at = clock_timestamp(), maint_pause_reason = 'e5'";
const RESUME: &str =
    "UPDATE journal.journal_meta SET maint_paused_at = NULL, maint_pause_reason = NULL";
/// An old reader of the event keytable: the second step of DETACH
/// CONCURRENTLY waits for it, with the leaf already pending.
const OLD_READER: &str = "LOCK TABLE ONLY journal.dedup_event_key IN ACCESS SHARE MODE";
const CANCEL_DETACH: &str = "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE usename = 'journal_maint' AND state = 'active' AND query LIKE '%DETACH PARTITION%CONCURRENTLY%'";
/// Polls of the pending state (100 ms apart) before the test gives up.
const PENDING_POLLS: usize = 300;
const DRIVE_TIMEOUT: Duration = Duration::from_secs(60);

/// Maintenance paused as superuser; resumed on `Drop`, also on panic.
struct MaintenancePaused;

impl MaintenancePaused {
    async fn start(admin: &PgPool) -> Self {
        ddl(admin, PAUSE.to_owned()).await.expect("pause");
        Self
    }
}

impl Drop for MaintenancePaused {
    fn drop(&mut self) {
        let out = exec(
            &primary_container(),
            "postgres",
            &["psql", "-qAt", "-d", "journal_e5", "-c", RESUME],
        );
        // A second panic while unwinding would abort the whole suite.
        if !out.status.success() && !std::thread::panicking() {
            panic!(
                "resume maintenance: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

/// The leaf's link to its parent: None when detached, else `inhdetachpending`.
async fn link(admin: &PgPool, leaf: i64) -> Option<bool> {
    sqlx::query_scalar("SELECT inhdetachpending FROM pg_inherits WHERE inhrelid = $1::bigint::oid")
        .bind(leaf)
        .fetch_optional(admin)
        .await
        .expect("pg_inherits")
}

async fn exists(admin: &PgPool, leaf: i64) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_class WHERE oid = $1::bigint::oid)")
        .bind(leaf)
        .fetch_one(admin)
        .await
        .expect("pg_class")
}

/// The pass beside the stopped round creates the missing forward leaves and
/// leaves admission open; the event leaf stays as the round left it.
async fn forward_pass(lifecycle: &mut Lifecycle, admin: &PgPool, events: &Events, pair: &Pair) {
    let left = link(admin, pair.event_leaf).await;
    let report = lifecycle.tick().await.expect("tick");
    assert!(report.created > 0, "{report:?} {:?}", codes(events));
    assert!(admission_open(admin).await, "{:?}", codes(events));
    assert_eq!(link(admin, pair.event_leaf).await, left, "{report:?}");
    assert!(exists(admin, pair.event_leaf).await, "{report:?}");
}

/// The event leaf is detached (no `pg_inherits` row) but not dropped: the
/// pause is set before the DETACH of the business leaf.
#[tokio::test]
#[ignore]
async fn forward_leaves_beside_a_detached_leaf() {
    let admin = admin().await;
    let maint = maint().await;
    let (lifecycle, events) = settled(&admin, LifecycleTimings::PRODUCTION).await;
    let paused: Arc<Mutex<Option<MaintenancePaused>>> = Arc::default();
    let (hook_admin, slot) = (admin.clone(), paused.clone());
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::BeforeDetach(1), move || {
        let (admin, slot) = (hook_admin.clone(), slot.clone());
        Box::pin(async move {
            let mut slot = slot.lock().await;
            if slot.is_none() {
                *slot = Some(MaintenancePaused::start(&admin).await);
            }
        })
    }));
    drop_forward_tail(&mut lifecycle, &admin, 3).await;
    let pair = pair(&admin, &maint, 20, 20).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let stopped = lifecycle.drive(pair.event_hour).await.expect("drive");
    assert_eq!(stopped, RoundOutcome::Paused);
    assert_eq!(link(&admin, pair.event_leaf).await, None, "detached");
    assert!(exists(&admin, pair.event_leaf).await, "not dropped");
    forward_pass(&mut lifecycle, &admin, &events, &pair).await;
    drop(paused.lock().await.take());
    finish(&mut lifecycle, &[pair.event_hour]).await;
}

/// The event leaf is pending: an old reader holds the second step of its
/// DETACH CONCURRENTLY, the pause is set and the DETACH cancelled.
#[tokio::test]
#[ignore]
async fn forward_leaves_beside_a_pending_leaf() {
    let admin = admin().await;
    let maint = maint().await;
    let (lifecycle, events) = settled(&admin, LifecycleTimings::PRODUCTION).await;
    let reader: Arc<Mutex<Option<Transaction<'static, Postgres>>>> = Arc::default();
    let armed = Arc::new(AtomicBool::new(true));
    let (hook_admin, slot, trigger) = (admin.clone(), reader.clone(), armed.clone());
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::BeforeDetach(0), move || {
        let (admin, slot, trigger) = (hook_admin.clone(), slot.clone(), trigger.clone());
        Box::pin(async move {
            if trigger.swap(false, Ordering::SeqCst) {
                let mut old = admin.begin().await.expect("old reader");
                sqlx::query(OLD_READER)
                    .execute(&mut *old)
                    .await
                    .expect("lock the parent");
                *slot.lock().await = Some(old);
            }
        })
    }));
    drop_forward_tail(&mut lifecycle, &admin, 3).await;
    let pair = pair(&admin, &maint, 20, 20).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let hour = pair.event_hour;
    let driving = tokio::spawn(async move {
        let outcome = lifecycle.drive(hour).await;
        (lifecycle, outcome)
    });
    let pending = wait_pending(&admin, pair.event_leaf).await;
    let paused = MaintenancePaused::start(&admin).await;
    sqlx::query(CANCEL_DETACH)
        .execute(&admin)
        .await
        .expect("cancel the DETACH");
    let (mut lifecycle, stopped) = tokio::time::timeout(DRIVE_TIMEOUT, driving)
        .await
        .expect("the drive stops")
        .expect("drive task");
    if let Some(old) = reader.lock().await.take() {
        old.rollback().await.expect("end the old reader");
    }
    assert!(pending, "the DETACH became pending");
    assert_eq!(stopped.expect("drive"), RoundOutcome::Paused);
    assert_eq!(link(&admin, pair.event_leaf).await, Some(true), "pending");
    forward_pass(&mut lifecycle, &admin, &events, &pair).await;
    drop(paused);
    finish(&mut lifecycle, &[pair.event_hour]).await;
}

async fn wait_pending(admin: &PgPool, leaf: i64) -> bool {
    for _ in 0..PENDING_POLLS {
        if link(admin, leaf).await == Some(true) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}
