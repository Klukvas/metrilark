//! The actual quota cycle hook under budget_sampler, including rollback of
//! its publication and retention together with the sampler's own writes.
use crate::fixture::{
    Rows, await_cycle, exec_ok, hour_start, insert, now, organization, project, reset, settle,
};
use crate::sampler::{config, options};
use chrono::{DateTime, Duration as Span, Utc};
use metrilark_ingestion::budget_sampler::{
    CycleDelta, HookError, Lane, QuotaRows, QuotaWindow, SamplerCycleHook, SamplerTestHooks,
    run_with_test_hooks,
};
use sqlx::{Connection as _, PgConnection, PgPool, Row as _};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::{sync::oneshot, task::JoinHandle};

struct Running(oneshot::Sender<()>, JoinHandle<()>);

impl Running {
    async fn stop(self) {
        let _ = self.0.send(());
        tokio::time::timeout(Duration::from_secs(30), self.1)
            .await
            .expect("stop deadline")
            .expect("join");
    }
}

fn start(hook: impl SamplerCycleHook + 'static) -> Running {
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(async move {
        run_with_test_hooks(
            options(),
            config("e6-quota"),
            hook,
            SamplerTestHooks::default(),
            async {
                let _ = stopped.await;
                "e6_stop"
            },
            |_| {},
        )
        .await
        .expect("quota sampler");
    });
    Running(stop, task)
}

const HELD: &str = "UPDATE journal.budget_snapshot SET seed_op_id = gen_random_uuid(), seed_phase = 'held_old_source', seed_target_dataset_id = (SELECT dataset_id FROM journal.journal_meta), seed_target_activation_id = (SELECT activation_id FROM journal.journal_meta), seed_target_epoch = (SELECT epoch FROM journal.journal_meta), seed_old_source_sha256 = sha256('e6') WHERE scope = 'global'";
const UNHELD: &str = "UPDATE journal.budget_snapshot SET seed_op_id = NULL, seed_phase = NULL, seed_target_dataset_id = NULL, seed_target_activation_id = NULL, seed_target_epoch = NULL, seed_old_source_sha256 = NULL WHERE scope = 'global'";

fn known(at: DateTime<Utc>) -> QuotaWindow {
    QuotaWindow {
        organization_id: organization(1),
        start: Some(at - Span::days(1)),
        end: Some(at + Span::days(29)),
        last_start: Some(at - Span::days(31)),
        trial: false,
    }
}

// This lazy CP pool is never acquired by the explicit test-window adapter.
fn quota(windows: Vec<QuotaWindow>) -> QuotaRows {
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy_with(options());
    QuotaRows::with_windows(pool, windows)
}

async fn old_usage(admin: &PgPool, org: uuid::Uuid, at: DateTime<Utc>, count: i64) {
    sqlx::query("INSERT INTO journal.quota_usage (organization_id, project_id, env_kind, source_class, bill_class, hour_utc, count) VALUES ($1,$2,1,1,1,$3,$4)")
        .bind(org).bind(project(1)).bind(at).bind(count).execute(admin).await.expect("old usage");
}

pub async fn state(admin: &PgPool) -> String {
    sqlx::query_scalar("SELECT jsonb_build_object('quota', (SELECT jsonb_agg(to_jsonb(q) ORDER BY q.organization_id,q.project_id,q.env_kind,q.source_class,q.bill_class,q.hour_utc) FROM journal.quota_usage q), 'snapshot', (SELECT jsonb_agg(to_jsonb(s) ORDER BY s.scope,s.organization_id,s.env_kind,s.source_class,s.bill_class) FROM journal.budget_snapshot s), 'cursor', (SELECT to_jsonb(c) FROM journal.sampler_cursor c), 'accepted', (SELECT jsonb_agg(to_jsonb(a) ORDER BY a.organization_id,a.lane) FROM journal.org_accepted_bytes a))::text")
        .fetch_one(admin).await.expect("atomic state")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn known_windows_publish_all_twelve_dimensions_and_unknown_is_missing() {
    let admin = reset().await;
    let at = hour_start(&admin).await;
    let sampler = start(quota(vec![known(at)]));
    let row = Rows::new(organization(1), Lane::Main, 500, now(&admin).await);
    let unknown_row = Rows::new(organization(2), Lane::Main, 400, now(&admin).await);
    settle(&admin, &insert(&admin, &[row, unknown_row]).await).await;
    let rows = sqlx::query("SELECT organization_id, env_kind, source_class, bill_class, window_count, written_at = (SELECT written_at FROM journal.budget_snapshot WHERE scope = 'global') FROM journal.budget_snapshot WHERE scope = 'quota' AND window_start = $1 ORDER BY env_kind,source_class,bill_class")
        .bind(known(at).start.expect("window start"))
        .fetch_all(&admin).await.expect("quota rows");
    assert_eq!(
        rows.len(),
        12,
        "every cell carries the counted window (2-38)"
    );
    for row in rows {
        assert_eq!(row.get::<uuid::Uuid, _>(0), organization(1));
        let dimension = (
            row.get::<i16, _>(1),
            row.get::<i16, _>(2),
            row.get::<i16, _>(3),
        );
        assert_eq!(row.get::<i64, _>(4), i64::from(dimension == (1, 1, 1)));
        assert!(row.get::<bool, _>(5), "same cycle publication timestamp");
    }
    let other_window: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM journal.budget_snapshot WHERE scope='quota' AND window_start <> $1",
    )
    .bind(known(at).start.expect("window start"))
    .fetch_one(&admin)
    .await
    .expect("window stamp");
    assert_eq!(other_window, 0, "no cell of another window");
    let unknown: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM journal.budget_snapshot WHERE scope='quota' AND organization_id=$1",
    )
    .bind(organization(2))
    .fetch_one(&admin)
    .await
    .expect("unknown rows");
    assert_eq!(
        unknown, 0,
        "missing CP window is unknown, never twelve zeros"
    );
    sqlx::query("UPDATE journal.budget_snapshot SET seeded_epoch=1 WHERE scope='organization' AND organization_id=$1")
        .bind(organization(1)).execute(&admin).await.expect("misplaced marker fixture");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let malformed = state(&admin).await;
    let next = Rows::new(organization(1), Lane::Main, 600, now(&admin).await);
    let position = insert(&admin, &[next]).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        state(&admin).await,
        malformed,
        "non-global seeded metadata closes the whole sampler before any writes"
    );
    sqlx::query("UPDATE journal.budget_snapshot SET seeded_epoch=NULL WHERE scope='organization' AND organization_id=$1")
        .bind(organization(1)).execute(&admin).await.expect("remove misplaced marker");
    settle(&admin, &position).await;
    sampler.stop().await;
}

/// 2-38: the CP read is behind the boundary of its own window from time to
/// time (a minute normally, longer while the control plane fails). While the
/// cache still holds the window that ended and knows no newer one, the cycle
/// publishes that window's own grid: twelve cells, the publication's
/// `written_at`, its own `window_start`, and a count clipped by its `end`, so
/// the hours of the next window never enter it. Admission then reads the new
/// window as zero plus its own delta instead of an unknown count (503).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn an_expired_window_publishes_its_own_grid_clipped_by_its_end() {
    let admin = reset().await;
    let at = hour_start(&admin).await;
    // The window ended an hour ago: its last hour is `at - 2 h`, and the hour
    // at `at - 1 h` is the first of the window the CP has not returned yet.
    let ended = QuotaWindow {
        organization_id: organization(1),
        start: Some(at - Span::days(30)),
        end: Some(at - Span::hours(1)),
        last_start: None,
        trial: true,
    };
    old_usage(&admin, organization(1), at - Span::hours(2), 5).await;
    old_usage(&admin, organization(1), at - Span::hours(1), 9).await;
    let sampler = start(quota(vec![ended.clone()]));
    await_cycle(&admin, Duration::from_secs(10)).await;
    let rows = sqlx::query("SELECT env_kind, source_class, bill_class, window_count, window_start FROM journal.budget_snapshot WHERE scope = 'quota' AND organization_id = $1 AND written_at = (SELECT written_at FROM journal.budget_snapshot WHERE scope = 'global') ORDER BY env_kind,source_class,bill_class")
        .bind(organization(1))
        .fetch_all(&admin).await.expect("quota rows");
    assert_eq!(
        rows.len(),
        12,
        "the window that ended keeps its own publication"
    );
    for row in rows {
        let dimension = (
            row.get::<i16, _>(0),
            row.get::<i16, _>(1),
            row.get::<i16, _>(2),
        );
        assert_eq!(
            row.get::<i64, _>(3),
            5 * i64::from(dimension == (1, 1, 1)),
            "the hour at the end belongs to the next window"
        );
        assert_eq!(
            row.get::<DateTime<Utc>, _>(4),
            ended.start.expect("window start"),
            "the row names the window it was counted over"
        );
    }
    sampler.stop().await;
}

async fn quota_rows(admin: &PgPool) -> Vec<(uuid::Uuid, DateTime<Utc>, i64)> {
    sqlx::query_as("SELECT organization_id,hour_utc,count FROM journal.quota_usage ORDER BY organization_id,hour_utc")
        .fetch_all(admin).await.expect("retained quota")
}

/// Pins the global publication time, so the 62-day cut lands on an hour.
async fn pin(admin: &PgPool, at: DateTime<Utc>) {
    sqlx::query("UPDATE journal.budget_snapshot SET written_at = $1 WHERE scope = 'global'")
        .bind(at)
        .execute(admin)
        .await
        .expect("pinned publication");
}

/// Both retention paths keep 62 days: an organization with a window by its
/// previous window, one the CP lists without a window (2-35) by 62 days alone.
/// A held seed image pauses both; a listed organization is never windowless.
/// The windowless cleanup runs on a tick of its own at leadership and then
/// hourly, never in the cycle that moves the cursor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn retention_keeps_sixty_two_days_with_and_without_a_window() {
    let admin = reset().await;
    let at = hour_start(&admin).await;
    let sampler = start(quota(vec![known(at)]));
    await_cycle(&admin, Duration::from_secs(10)).await;
    // A held seed image pauses retention: the sampler waits and prunes nothing.
    exec_ok(&admin, HELD).await;
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    for org in [organization(1), organization(2)] {
        old_usage(&admin, org, at - Span::days(63), 7).await;
        old_usage(&admin, org, at - Span::days(61), 8).await;
    }
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let mut direct = PgConnection::connect_with(&options())
        .await
        .expect("sampler prune session");
    QuotaRows::prune_for_test(&mut direct, &[known(at)], at)
        .await
        .expect("production prune SQL while held");
    QuotaRows::prune_windowless_for_test(&mut direct, &[organization(1)])
        .await
        .expect("production windowless SQL while held");
    assert_eq!(
        quota_rows(&admin).await.len(),
        4,
        "no retention while the old seed source is held"
    );
    // Without a running sampler: an organization the CP listed is not windowless.
    sampler.stop().await;
    exec_ok(&admin, UNHELD).await;
    QuotaRows::prune_windowless_for_test(&mut direct, &[organization(1), organization(2)])
        .await
        .expect("listed organizations");
    assert_eq!(
        quota_rows(&admin).await.len(),
        4,
        "listed organizations keep their rows"
    );
    // The boundary itself: with the publication pinned to `at`, the hour
    // exactly 62 days before it stays and the older one goes.
    let written: DateTime<Utc> =
        sqlx::query_scalar("SELECT written_at FROM journal.budget_snapshot WHERE scope = 'global'")
            .fetch_one(&admin)
            .await
            .expect("publication time");
    pin(&admin, at).await;
    old_usage(&admin, organization(2), at - Span::days(62), 9).await;
    QuotaRows::prune_windowless_for_test(&mut direct, &[organization(1)])
        .await
        .expect("windowless at the boundary");
    pin(&admin, written).await;
    assert_eq!(
        quota_rows(&admin).await,
        [
            (organization(1), at - Span::days(63), 7),
            (organization(1), at - Span::days(61), 8),
            (organization(2), at - Span::days(62), 9),
            (organization(2), at - Span::days(61), 8),
        ],
        "62 days exactly are kept, the older hour of the unlisted organization goes"
    );
    // Leadership runs the cleanup on a reporting tick (the mirror may take the
    // first): the 62-day hour is now older than the live publication.
    let sampler = start(quota(vec![known(at)]));
    for _ in 0..3 {
        await_cycle(&admin, Duration::from_secs(10)).await;
    }
    assert_eq!(
        quota_rows(&admin).await,
        [
            (organization(1), at - Span::days(61), 8),
            (organization(2), at - Span::days(61), 8),
        ],
        "63 days pruned on both paths, 61 kept"
    );
    // Plain cycles never run it: an old windowless hour waits for its turn.
    old_usage(&admin, organization(2), at - Span::days(63), 10).await;
    for _ in 0..3 {
        await_cycle(&admin, Duration::from_secs(10)).await;
    }
    assert_eq!(
        quota_rows(&admin).await,
        [
            (organization(1), at - Span::days(61), 8),
            (organization(2), at - Span::days(63), 10),
            (organization(2), at - Span::days(61), 8),
        ],
        "no windowless cleanup inside a cycle"
    );
    sampler.stop().await;
}

struct RefusingQuota {
    inner: QuotaRows,
    fail: Arc<AtomicBool>,
}
impl SamplerCycleHook for RefusingQuota {
    async fn prepare(&self, at: DateTime<Utc>) -> Result<(), HookError> {
        self.inner.prepare(at).await
    }
    async fn apply(&self, tx: &mut PgConnection, delta: &CycleDelta) -> Result<(), HookError> {
        self.inner.apply(tx, delta).await?;
        if self.fail.load(Ordering::SeqCst) {
            return Err(HookError {
                code: "e6_quota_refused",
                sqlstate: None,
            });
        }
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn hook_failure_rolls_back_quota_usage_rows_and_cursor_together() {
    let admin = reset().await;
    let at = hour_start(&admin).await;
    let fail = Arc::new(AtomicBool::new(false));
    let sampler = start(RefusingQuota {
        inner: quota(vec![known(at)]),
        fail: fail.clone(),
    });
    await_cycle(&admin, Duration::from_secs(10)).await;
    fail.store(true, Ordering::SeqCst);
    // Allow a cycle already inside the hook to finish before taking the baseline.
    tokio::time::sleep(Duration::from_secs(1)).await;
    old_usage(&admin, organization(1), at - Span::days(63), 9).await;
    let before = state(&admin).await;
    let row = Rows::new(organization(1), Lane::Main, 500, now(&admin).await);
    let position = insert(&admin, &[row]).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        state(&admin).await,
        before,
        "quota publish/prune, usage, Sc, byte counters and snapshots all rollback"
    );
    fail.store(false, Ordering::SeqCst);
    settle(&admin, &position).await;
    let count: i64 = sqlx::query_scalar(
        "SELECT sum(count)::bigint FROM journal.quota_usage WHERE organization_id=$1",
    )
    .bind(organization(1))
    .fetch_one(&admin)
    .await
    .expect("usage");
    assert_eq!(
        count, 1,
        "successful retry accounts once and prunes old data"
    );
    sampler.stop().await;
}
