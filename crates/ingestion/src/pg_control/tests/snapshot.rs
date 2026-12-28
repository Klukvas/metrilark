//! The budget snapshot under faults: a read that panics, a read that has to
//! share the request deadline with a slow record load, and every refusal
//! condition from the snapshot values to the cause the record carries.
mod body_refresh;

use super::super::engine::{ControlCore, LOAD_DEADLINE};
use super::super::source::UtcClock;
use super::fakes::{LIMITS, ORGANIZATION, Reply, Rig, TokioClock, key_share_full, open_budget};
use super::{advance, millis, public, secs, served, settle};
use crate::budget_sampler::{HORIZON_STALLED_ALL, Lane, limits};
use crate::http::tests::recorder::CounterLog;
use crate::http::tests::support::{PUBLIC, Writer, call, ring};
use crate::http::{EVENTS_PATH, HttpConfig, ingest_router_with_config};
use crate::journal::{EnvKind, UnavailableReason};
use crate::journal_pg::{BudgetSnapshot, OrganizationBudget};
use crate::pg_control::source::BudgetRead;
use crate::retry::FixedJitter;
use axum::body::Body;
use axum::http::{HeaderMap, Request};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::time::Instant;

/// Before the guard, the panic left the read "in flight" for good: no read
/// ever started again and every request turned stale at 30 s.
#[tokio::test(start_paused = true)]
async fn a_panicking_read_does_not_stop_later_reads() {
    let rig = Rig::new();
    let key = public(1);
    rig.budget.panic_next(1);
    served(&rig, &key).await;
    settle().await;
    assert_eq!(rig.budget.reads(), 1);
    advance(secs(2)).await;
    served(&rig, &key).await;
    settle().await;
    assert_eq!(rig.budget.reads(), 2, "the next due read runs");
    let record = served(&rig, &key).await;
    assert_eq!(record.budget_refusal, None, "and its snapshot is used");
}

/// Before the fix the snapshot read started only after the 300 ms record
/// load; with a 200 ms read it ended past the 400 ms deadline and the request
/// carried `BudgetSnapshotStale`.
#[tokio::test(start_paused = true)]
async fn after_a_quiet_spell_the_snapshot_is_read_alongside_the_record() {
    let rig = Rig::new();
    served(&rig, &public(1)).await;
    advance(secs(31)).await;
    rig.budget.delay(millis(200));
    rig.loader.set(Reply::Slow(millis(300)));
    let record = served(&rig, &public(2)).await;
    assert_eq!(record.budget_refusal, None);
    assert_eq!(rig.loader.calls(), 2);
}

/// Before the fix every request waited its whole deadline for the running
/// read while no fresh snapshot was held: with a journal that hangs each of
/// them took 400 ms to be refused, and the in-flight limit ran out first.
#[tokio::test(start_paused = true)]
async fn a_hung_journal_holds_requests_only_until_its_first_read_fails() {
    let missing = Some(UnavailableReason::BudgetSnapshotMissing);
    let rig = Rig::new();
    let key = public(1);
    rig.budget.delay(secs(3600));
    let before = Instant::now();
    assert_eq!(served(&rig, &key).await.budget_refusal, missing);
    assert_eq!(
        Instant::now() - before,
        LOAD_DEADLINE,
        "the first one waits"
    );
    // The hung read is cut at its own deadline of 2 s.
    advance(secs(2)).await;
    for _ in 0..10 {
        let before = Instant::now();
        assert_eq!(served(&rig, &key).await.budget_refusal, missing);
        assert_eq!(Instant::now(), before, "answered at once while reads fail");
        advance(secs(1)).await;
    }
    assert!(rig.budget.reads() >= 5, "and the reads go on");
    rig.budget.delay(millis(0));
    // Past the deadline of whichever read is still hanging.
    advance(millis(2_100)).await;
    let before = Instant::now();
    assert_eq!(served(&rig, &key).await.budget_refusal, missing);
    assert_eq!(Instant::now(), before, "this one started the good read");
    settle().await;
    assert_eq!(served(&rig, &key).await.budget_refusal, None);
}

/// After a quiet spell a request waits for the read again, whatever the last
/// read before the spell had ended with.
#[tokio::test(start_paused = true)]
async fn a_failure_before_a_quiet_spell_does_not_stop_the_wait_after_it() {
    let rig = Rig::new();
    let key = public(1);
    rig.budget.set(BudgetRead::Failed);
    served(&rig, &key).await;
    rig.budget.set(BudgetRead::snapshot(open_budget()));
    rig.budget.delay(millis(100));
    advance(secs(31)).await;
    let record = served(&rig, &key).await;
    assert_eq!(record.budget_refusal, None, "waited for the read");
}

fn exhausted_organization(change: impl FnOnce(&mut OrganizationBudget)) -> BudgetSnapshot {
    let mut budget = OrganizationBudget::default();
    change(&mut budget);
    BudgetSnapshot {
        organizations: HashMap::from([(ORGANIZATION, budget)]),
        ..open_budget()
    }
}

fn global(change: impl FnOnce(&mut crate::journal_pg::GlobalBudget)) -> BudgetSnapshot {
    let mut snapshot = open_budget();
    change(&mut snapshot.global);
    snapshot
}

/// One snapshot per condition, each at its limit and nothing else wrong.
fn conditions() -> Vec<(BudgetRead, EnvKind, UnavailableReason)> {
    let l = limits();
    let lag = u64::try_from(HORIZON_STALLED_ALL.as_millis()).expect("lag") + 1;
    let fresh = |snapshot| BudgetRead::snapshot(snapshot);
    vec![
        (
            fresh(global(|g| g.free_bytes = l.free_min_bytes - 1)),
            EnvKind::Production,
            UnavailableReason::VolumeLow,
        ),
        (
            fresh(global(|g| g.unprocessed_bytes = l.journal_bytes)),
            EnvKind::Production,
            UnavailableReason::JournalFull,
        ),
        (
            fresh(global(|g| g.key_bytes = l.key_bytes)),
            EnvKind::Production,
            UnavailableReason::KeyBudget,
        ),
        (
            fresh(global(|g| g.horizon_lag_ms = lag)),
            EnvKind::Production,
            UnavailableReason::HorizonStalledAll,
        ),
        (
            fresh(exhausted_organization(|o| {
                o.unprocessed_bytes = l.organization_journal_bytes
            })),
            EnvKind::Production,
            UnavailableReason::OrganizationJournalShare,
        ),
        (
            fresh(global(|g| g.side_pool_bytes = l.side_pool_bytes)),
            EnvKind::Staging,
            UnavailableReason::SideStagingPool,
        ),
        (
            fresh(exhausted_organization(|o| {
                o.side_bytes = l.organization_side_bytes
            })),
            EnvKind::Staging,
            UnavailableReason::OrganizationSideShare,
        ),
        (
            BudgetRead::NoGlobalRow,
            EnvKind::Production,
            UnavailableReason::BudgetSnapshotMissing,
        ),
    ]
}

async fn refusal(read: BudgetRead, env_kind: EnvKind) -> Option<UnavailableReason> {
    let rig = Rig::new();
    rig.loader.shape(|record| record.tenant.env_kind = env_kind);
    rig.budget.set(read);
    served(&rig, &public(1)).await.budget_refusal
}

#[tokio::test(start_paused = true)]
async fn each_snapshot_condition_reaches_the_record_as_its_own_cause() {
    for (read, env_kind, expected) in conditions() {
        assert_eq!(
            refusal(read.clone(), env_kind).await,
            Some(expected),
            "{expected:?}"
        );
        // The side lane only: the same values on production pass.
        if env_kind == EnvKind::Staging {
            assert_eq!(
                refusal(read, EnvKind::Production).await,
                None,
                "{expected:?}"
            );
        }
    }
    // Stale: the last good snapshot outlived its 30 s and no read succeeds.
    let rig = Rig::new();
    served(&rig, &public(1)).await;
    rig.budget.set(BudgetRead::Failed);
    advance(secs(31)).await;
    let record = served(&rig, &public(1)).await;
    assert_eq!(
        record.budget_refusal,
        Some(UnavailableReason::BudgetSnapshotStale)
    );
}

/// A staging identifier with a valid check sum; the fake loader answers for
/// any credential.
const STAGING_PUBLIC: &str = "mlk_stg_pk_000g40r40m30e209185gr38e1wgt96pd8";

/// The router over one core that shares the rig's loader, budget and clock.
struct Through {
    router: axum::Router,
    writer: Arc<Writer>,
    clock: TokioClock,
    core: Arc<super::fakes::Core>,
}

impl Through {
    fn new(rig: &Rig) -> Self {
        let core = Arc::new(ControlCore::new(
            rig.loader.clone(),
            rig.budget.clone(),
            rig.clock.clone(),
            LIMITS,
        ));
        let writer = Arc::new(Writer::new());
        let config = HttpConfig {
            retry_jitter: Arc::new(FixedJitter::Center),
            ..HttpConfig::default()
        };
        let router = ingest_router_with_config(writer.clone(), core.clone(), ring(), config);
        Self {
            router: router.expect("router"),
            writer,
            clock: rig.clock.clone(),
            core,
        }
    }

    /// One browser request: status, headers and what reached the writer so
    /// far. The journal reads the clock of the core, so a request the
    /// router lets through is decided at the same instant and accepted.
    async fn send(&self, env_kind: EnvKind) -> (u16, HeaderMap, usize) {
        let event = serde_json::json!({
            "schema_version": 1,
            "event_id": "019a0015-0000-7000-8000-000000000001",
            "name": "purchase",
            "occurred_at": self.clock.now(),
        });
        self.send_event(env_kind, event).await
    }

    async fn send_event(
        &self,
        env_kind: EnvKind,
        event: serde_json::Value,
    ) -> (u16, HeaderMap, usize) {
        self.writer.journal.clocks.set_utc(self.clock.now());
        let pid = match env_kind {
            EnvKind::Production => PUBLIC,
            EnvKind::Staging => STAGING_PUBLIC,
        };
        let request = Request::builder()
            .method("POST")
            .uri(EVENTS_PATH)
            .header("content-type", "application/json")
            .header("x-metrilark-project", pid)
            .body(Body::from(event.to_string()))
            .expect("request");
        let (status, headers, _) = call(&self.router, request).await;
        (status, headers, self.writer.calls())
    }
}

fn refused(log: &CounterLog, reason: UnavailableReason) -> u64 {
    let labels = [("status", "503"), ("reason", reason.code())];
    log.total("ingest_responses_total", &labels)
}

/// From the values of the snapshot to the header and the metric, with
/// nothing scripted in between: the real core lays the verdict over the
/// record and the router answers from it.
#[tokio::test(start_paused = true)]
async fn each_snapshot_condition_reaches_the_client_as_its_503() {
    for (read, env_kind, expected) in conditions() {
        let log = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&log);
        let rig = Rig::new();
        rig.loader.shape(|record| record.tenant.env_kind = env_kind);
        rig.budget.set(read);
        let (status, headers, written) = Through::new(&rig).send(env_kind).await;
        assert_eq!(status, 503, "{expected:?}");
        assert_eq!(headers["retry-after"], "15", "{expected:?}");
        assert_eq!(written, 0, "{expected:?}");
        assert_eq!(refused(&log, expected), 1, "{expected:?}");
    }
}

/// ADR-0004, amendment of 2026-12-28: a free production report is admitted
/// against the lane its bytes are counted in. A full staging pool does not
/// stop it, and it adds nothing to that pool.
#[tokio::test(start_paused = true)]
async fn a_production_report_is_admitted_and_counted_in_the_main_lane() {
    for (env_kind, status) in [(EnvKind::Production, 202), (EnvKind::Staging, 503)] {
        let rig = Rig::new();
        rig.loader.shape(|record| record.tenant.env_kind = env_kind);
        let full = limits().side_pool_bytes;
        rig.budget
            .set(BudgetRead::snapshot(global(|g| g.side_pool_bytes = full)));
        let through = Through::new(&rig);
        let report = serde_json::json!({
            "schema_version": 1,
            "event_id": "019a0015-0000-7000-8000-000000000002",
            "name": "engagement",
            "occurred_at": through.clock.now(),
            "pageview_id": "019a0015-0000-7000-8000-000000000001",
            "engaged_ms": 1_000,
        });
        let (answered, _, _) = through.send_event(env_kind, report).await;
        assert_eq!(answered, status, "{env_kind:?}");
        for record in through.writer.journal.snapshot().records {
            assert_eq!(record.bill_class, crate::record::BillClass::Diagnostic);
            let counted = Lane::of(crate::pg_writer::env_kind(record.env_kind));
            assert_eq!(counted, Lane::Main);
        }
    }
}

/// The ninth cause is an age, not a value: the last good snapshot turns
/// stale 30 s after the reads began to fail.
#[tokio::test(start_paused = true)]
async fn a_snapshot_older_than_30_seconds_reaches_the_client_as_its_503() {
    let log = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    let rig = Rig::new();
    let through = Through::new(&rig);
    let (status, _, written) = through.send(EnvKind::Production).await;
    assert_eq!((status, written), (202, 1), "accepted while fresh");
    rig.budget.set(BudgetRead::Failed);
    advance(secs(31)).await;
    let (status, headers, written) = through.send(EnvKind::Production).await;
    assert_eq!((status, written), (503, 1));
    assert_eq!(headers["retry-after"], "15");
    assert_eq!(refused(&log, UnavailableReason::BudgetSnapshotStale), 1);
}

/// The full key share of the organization is the client's own limit: 429
/// `rate_limited` with `Retry-After: 60`, from the snapshot to the header.
#[tokio::test(start_paused = true)]
async fn a_full_key_share_reaches_the_client_as_429_with_60_seconds() {
    let rig = Rig::new();
    let through = Through::new(&rig);
    rig.budget.set(BudgetRead::snapshot(key_share_full()));
    let (status, headers, written) = through.send(EnvKind::Production).await;
    assert_eq!((status, written), (429, 0));
    assert_eq!(headers["retry-after"], "60");
    // With the share free again the same request is written.
    rig.budget.set(BudgetRead::snapshot(open_budget()));
    advance(secs(2)).await;
    through.send(EnvKind::Production).await;
    settle().await;
    let (status, _, written) = through.send(EnvKind::Production).await;
    assert_eq!((status, written), (202, 1), "accepted");
}
