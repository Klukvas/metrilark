//! Failed public identifier searches end to end (ADR-0004 п. 5, 2-37): the
//! router, the real adapter core with its caches, and a scripted primary that
//! knows one project.
use super::fakes::{FakeLoader, Reply, Rig};
use super::{advance, public, secs, settle};
use crate::admission::{FailedLookupRefusal, PublicIdGate, RateLimits};
use crate::http::tests::{
    recorder::CounterLog,
    support::{self, PUBLIC, Writer, call, event, ring},
};
use crate::http::{ControlPlane, EVENTS_PATH, HttpConfig, Lookup, ingest_router_with_config};
use crate::journal::{IngestContext, VisitorSalt};
use crate::retry::FixedJitter;
use axum::{Router, body::Body, extract::ConnectInfo, http::Request};
use std::net::SocketAddr;
use std::sync::Arc;

/// n_live = 1 in the open budget: every nominal value times 1.1.
const PREFIX_BURST: usize = 22;
const SERVICE_BURST: usize = 55;

struct Stack {
    router: Router,
    loader: Arc<FakeLoader>,
    writer: Arc<Writer>,
}

impl Stack {
    async fn new(jitter: FixedJitter) -> Self {
        let rig = Rig::new();
        rig.loader
            .shape(|record| record.context = Arc::new(writable_context()));
        rig.loader.set(Reply::Only(PUBLIC.to_owned()));
        let Rig { core, loader, .. } = rig;
        let writer = Arc::new(Writer::new());
        let config = HttpConfig {
            retry_jitter: Arc::new(jitter),
            ..HttpConfig::default()
        };
        let router = ingest_router_with_config(writer.clone(), Arc::new(core), ring(), config)
            .expect("router");
        let stack = Self {
            router,
            loader,
            writer,
        };
        // The project is in the positive cache, the sampler cut is read.
        let recorder = CounterLog::default();
        let first = {
            let _local = metrics::set_default_local_recorder(&recorder);
            stack.status(PUBLIC, "198.51.100.7:1").await
        };
        settle().await;
        let second = stack.status(PUBLIC, "198.51.100.7:1").await;
        assert_eq!((first, second), (202, 202), "{}", recorder.text());
        stack
    }

    async fn send(
        &self,
        pid: &str,
        address: &str,
    ) -> (u16, axum::http::HeaderMap, serde_json::Value) {
        let mut request = Request::builder()
            .method("POST")
            .uri(EVENTS_PATH)
            .header("content-type", "application/json")
            .header("x-metrilark-project", pid)
            .body(Body::from(event().to_string()))
            .expect("request");
        request
            .extensions_mut()
            .insert(ConnectInfo(address.parse::<SocketAddr>().expect("address")));
        call(&self.router, request).await
    }

    async fn status(&self, pid: &str, address: &str) -> u16 {
        self.send(pid, address).await.0
    }

    /// Distinct unknown identifiers from `address` answered 401 before the
    /// first other status, which is returned with them.
    async fn misses_until_refused(
        &self,
        from: u32,
        address: impl Fn(u32) -> String,
    ) -> (usize, u16) {
        for index in from..from + 1000 {
            let status = self.status(&pid(index), &address(index)).await;
            if status != 401 {
                return ((index - from) as usize, status);
            }
        }
        panic!("the failed-search budget never ran out");
    }
}

/// Open journal budgets, a step-6 grant and the visitor salt of the day: a
/// request with a client address gets its 202.
fn writable_context() -> IngestContext {
    let context = support::context();
    IngestContext {
        salts: vec![VisitorSalt {
            timezone: chrono_tz::UTC,
            analytic_date: support::now().date_naive(),
            usage: context.coverage.clone(),
            bytes: vec![7; 32].into(),
        }],
        ..context
    }
}

/// A well-formed production identifier that no project owns.
fn pid(index: u32) -> String {
    let mut entropy = [0xa5; 16];
    entropy[..4].copy_from_slice(&index.to_le_bytes());
    crate::ids::encode_public("prod", "pk", &entropy).expect("identifier")
}

/// One /24 per index: the prefix buckets never run out first.
fn spread(index: u32) -> String {
    format!("10.{}.{}.1:1", index / 256, index % 256)
}

#[tokio::test(start_paused = true)]
async fn random_identifiers_exhaust_the_service_bucket_while_a_cached_project_is_admitted() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    for (jitter, retry) in [
        (FixedJitter::Lowest, "4"),
        (FixedJitter::Center, "5"),
        (FixedJitter::Highest, "6"),
    ] {
        let stack = Stack::new(jitter).await;
        let (misses, status) = stack.misses_until_refused(0, spread).await;
        assert_eq!((misses, status), (SERVICE_BURST, 503));
        let searches = stack.loader.calls();
        assert_eq!(
            searches,
            1 + SERVICE_BURST,
            "the refused request sent no search"
        );

        let (status, headers, body) = stack.send(&pid(10_000), "203.0.113.1:1").await;
        assert_eq!(status, 503);
        assert_eq!(body["code"], "temporarily_unavailable");
        assert!(body.get("scope").is_none());
        assert_eq!(headers["retry-after"], retry);
        // A cached project keeps working, a negative-cache hit stays 401:
        // the 503 is only for an identifier outside both caches.
        let writes = stack.writer.calls();
        assert_eq!(stack.status(PUBLIC, "203.0.113.2:1").await, 202);
        assert_eq!(stack.writer.calls(), writes + 1);
        assert_eq!(stack.status(&pid(0), "203.0.113.3:1").await, 401);
        assert_eq!(stack.loader.calls(), searches);

        // The bucket refills at its rate: 22 a second at n_live = 1.
        advance(secs(1)).await;
        assert_eq!(stack.status(&pid(20_000), "203.0.113.4:1").await, 401);
        assert_eq!(stack.loader.calls(), searches + 1);
    }
    assert_eq!(
        recorder.total(
            "ingest_responses_total",
            &[("status", "503"), ("reason", "public_id_lookup_limit")]
        ),
        6
    );
    assert_eq!(
        recorder.total(
            "ingest_failed_lookup_refusals_total",
            &[("kind", "public_id"), ("scope", "service")]
        ),
        6
    );
    assert_eq!(
        recorder.total(
            "ingest_cp_lookup_total",
            &[("channel", "public"), ("result", "limited")]
        ),
        6
    );
}

#[tokio::test(start_paused = true)]
async fn negative_cache_hits_never_spend_the_prefix_budget() {
    let stack = Stack::new(FixedJitter::Center).await;
    let address = |_| "192.0.2.10:1".to_owned();
    for _ in 0..100 {
        assert_eq!(stack.status(&pid(0), &address(0)).await, 401);
    }
    assert_eq!(stack.loader.calls(), 2, "one search for a hundred misses");
    // One failure spent of the burst: the rest is intact.
    let (misses, status) = stack.misses_until_refused(1, address).await;
    assert_eq!((misses, status), (PREFIX_BURST - 1, 429));
}

#[tokio::test(start_paused = true)]
async fn an_empty_prefix_bucket_refuses_before_the_search() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let stack = Stack::new(FixedJitter::Center).await;
    let address = |_| "192.0.2.10:1".to_owned();
    let (misses, status) = stack.misses_until_refused(0, address).await;
    assert_eq!((misses, status), (PREFIX_BURST, 429));
    let searches = stack.loader.calls();
    assert_eq!(searches, 1 + PREFIX_BURST);

    let (status, headers, body) = stack.send(&pid(5_000), "192.0.2.77:1").await;
    assert_eq!(status, 429);
    assert_eq!(body["code"], "rate_limited");
    assert_eq!(body["scope"], "ip_prefix");
    // One search back at 66 an hour.
    assert_eq!(headers["retry-after"], "55");
    assert_eq!(stack.loader.calls(), searches, "no search was sent");
    assert_eq!(stack.writer.calls(), 2, "only the two warm-up writes");

    // The prefix keeps its cached project and its negative-cache hits; other
    // prefixes still search.
    assert_eq!(stack.status(PUBLIC, "192.0.2.10:1").await, 202);
    assert_eq!(stack.status(&pid(0), "192.0.2.10:1").await, 401);
    assert_eq!(stack.status(&pid(5_000), "192.0.3.1:1").await, 401);
    assert_eq!(stack.loader.calls(), searches + 1);
    assert_eq!(
        recorder.total(
            "ingest_failed_lookup_refusals_total",
            &[("kind", "public_id"), ("scope", "ip_prefix")]
        ),
        2
    );
}

#[tokio::test(start_paused = true)]
async fn a_refused_search_serves_a_stale_public_record_and_pauses_nothing() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let rig = Rig::new();
    let rates = Arc::new(RateLimits::default());
    let gate = PublicIdGate::new(rates.clone(), Some("192.0.2.1".parse().unwrap()), None);
    let known = public(1);
    let Lookup::Resolved(_) = rig.core.lookup_gated(&known, &gate).await else {
        panic!("loaded");
    };
    // Empty the prefix: the unknown-live scale gives a burst of 11.
    for _ in 0..11 {
        gate.reserve().expect("budget").failed();
    }
    assert!(gate.reserve().is_err());
    // Past 60 s the record is stale: a load would be sent, the gate refuses.
    advance(secs(61)).await;
    let Lookup::Resolved(record) = rig.core.lookup_gated(&known, &gate).await else {
        panic!("served stale");
    };
    assert!(record.stale_until.is_some());
    // Counted as a refusal of the gate though the request is served.
    let refusals = [("kind", "public_id"), ("scope", "ip_prefix")];
    assert_eq!(
        recorder.total("ingest_failed_lookup_refusals_total", &refusals),
        1
    );
    assert_eq!(
        recorder.total(
            "ingest_cp_lookup_total",
            &[("channel", "public"), ("result", "stale")]
        ),
        1
    );
    assert!(matches!(
        rig.core.lookup_gated(&public(2), &gate).await,
        Lookup::Limited(FailedLookupRefusal::Prefix(_))
    ));
    assert_eq!(rig.loader.calls(), 1, "refused loads send no read");
    // Not paused: an ungated lookup reads the key at once.
    let Lookup::Resolved(record) = rig.core.lookup(&known).await else {
        panic!("reloaded");
    };
    assert!(record.stale_until.is_none());
    assert_eq!(rig.loader.calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn only_an_unknown_answer_from_primary_spends_the_gate() {
    let rig = Rig::new();
    let rates = Arc::new(RateLimits::default());
    let gate = PublicIdGate::new(rates, Some("192.0.2.1".parse().unwrap()), None);
    // Positive hits, a failed read and a record: nothing spent.
    for _ in 0..30 {
        assert!(matches!(
            rig.core.lookup_gated(&public(1), &gate).await,
            Lookup::Resolved(_)
        ));
    }
    rig.loader.set(Reply::Fail);
    for key in 2..30 {
        assert!(matches!(
            rig.core.lookup_gated(&public(key), &gate).await,
            Lookup::Unavailable
        ));
    }
    rig.loader.set(Reply::Unknown);
    let mut unknown = 0;
    for key in 100..200 {
        match rig.core.lookup_gated(&public(key), &gate).await {
            Lookup::Unknown => unknown += 1,
            Lookup::Limited(FailedLookupRefusal::Prefix(_)) => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(unknown, 11, "the whole burst was left for primary misses");
}

const ADDRESS: &str = "192.0.2.1";

fn gate(rates: &Arc<RateLimits>) -> PublicIdGate {
    PublicIdGate::new(rates.clone(), Some(ADDRESS.parse().unwrap()), None)
}

/// Spends what is left of the prefix budget and says how much that was:
/// 11 when nothing was spent (unknown-live scale).
fn left(rates: &Arc<RateLimits>) -> usize {
    let gate = gate(rates);
    let mut spent = 0;
    while let Ok(permit) = gate.reserve() {
        permit.failed();
        spent += 1;
        assert!(spent <= 11, "the prefix burst is 11");
    }
    spent
}

/// One request load holds the only load slot for the whole deadline.
fn hold_the_slot(rig: &Arc<Rig>) -> tokio::task::JoinHandle<Lookup> {
    rig.loader.set(Reply::Hang);
    let holder = rig.clone();
    tokio::spawn(async move { holder.core.lookup(&public(999)).await })
}

#[tokio::test(start_paused = true)]
async fn a_request_cancelled_while_it_waits_for_a_slot_spends_nothing() {
    let rig = Rig::limited(1, 0);
    let rates = Arc::new(RateLimits::default());
    let holder = hold_the_slot(&rig);
    settle().await;
    // 20 × 10 ms stays inside the holder's 300 ms of slot wait.
    for key in 0..20 {
        let gate = gate(&rates);
        let credential = public(key);
        let lookup = rig.core.lookup_gated(&credential, &gate);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), lookup)
                .await
                .is_err(),
            "cancelled in the slot queue: key {key}, calls {}",
            rig.loader.calls()
        );
    }
    assert_eq!(rig.loader.calls(), 1, "only the holder read");
    holder.await.expect("holder");
    assert_eq!(left(&rates), 11);
}

#[tokio::test(start_paused = true)]
async fn a_request_cancelled_after_its_read_was_sent_spends() {
    let rig = Rig::new();
    let rates = Arc::new(RateLimits::default());
    rig.loader.set(Reply::Hang);
    let gate = gate(&rates);
    let credential = public(1);
    let lookup = rig.core.lookup_gated(&credential, &gate);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), lookup)
            .await
            .is_err()
    );
    assert_eq!(rig.loader.calls(), 1, "the read was sent");
    assert_eq!(left(&rates), 10);
}

#[tokio::test(start_paused = true)]
async fn a_load_answered_by_the_cache_after_its_slot_wait_spends_nothing() {
    let rig = Rig::limited(1, 0);
    let rates = Arc::new(RateLimits::default());
    // An ungated load of the key holds the slot and leaves "unknown" behind.
    rig.loader
        .set(Reply::SlowUnknown(std::time::Duration::from_millis(100)));
    let holder = rig.clone();
    let first = tokio::spawn(async move { holder.core.lookup(&public(1)).await });
    settle().await;
    let gate = gate(&rates);
    assert!(matches!(
        rig.core.lookup_gated(&public(1), &gate).await,
        Lookup::Unknown
    ));
    assert!(matches!(first.await.expect("holder"), Lookup::Unknown));
    assert_eq!(
        rig.loader.calls(),
        1,
        "the waiting load found the negative entry"
    );
    assert_eq!(left(&rates), 11);
}

#[tokio::test(start_paused = true)]
async fn a_load_that_got_no_slot_in_time_spends_nothing() {
    let rig = Rig::limited(1, 0);
    let rates = Arc::new(RateLimits::default());
    let holder = hold_the_slot(&rig);
    settle().await;
    let gate = gate(&rates);
    assert!(matches!(
        rig.core.lookup_gated(&public(1), &gate).await,
        Lookup::Unavailable
    ));
    assert_eq!(rig.loader.calls(), 1, "no read was sent");
    holder.await.expect("holder");
    assert_eq!(left(&rates), 11);
}

/// `count` concurrent gated lookups of one identifier from one /24, with
/// load slots to spare: nothing but the coalescing keeps them to one read.
async fn concurrent(rig: &Arc<Rig>, rates: &Arc<RateLimits>, count: usize) -> Vec<Lookup> {
    let loads: Vec<_> = (0..count)
        .map(|_| {
            let (rig, rates) = (rig.clone(), rates.clone());
            tokio::spawn(async move { rig.core.lookup_gated(&public(1), &gate(&rates)).await })
        })
        .collect();
    let mut answers = Vec::new();
    for load in loads {
        answers.push(load.await.expect("load"));
    }
    answers
}

#[tokio::test(start_paused = true)]
async fn concurrent_requests_for_one_known_cold_identifier_cost_one_read() {
    let rig = Rig::limited(16, 0);
    let rates = Arc::new(RateLimits::default());
    rig.loader
        .set(Reply::Slow(std::time::Duration::from_millis(50)));
    // More than the prefix burst of 11: pending units would refuse them.
    for lookup in concurrent(&rig, &rates, 40).await {
        assert!(matches!(lookup, Lookup::Resolved(_)), "{lookup:?}");
    }
    assert_eq!(rig.loader.calls(), 1, "one read for forty requests");
    assert_eq!(left(&rates), 11);
}

#[tokio::test(start_paused = true)]
async fn concurrent_requests_for_one_unknown_identifier_cost_one_read_and_one_unit() {
    let rig = Rig::limited(16, 0);
    let rates = Arc::new(RateLimits::default());
    rig.loader
        .set(Reply::SlowUnknown(std::time::Duration::from_millis(50)));
    for lookup in concurrent(&rig, &rates, 40).await {
        assert!(matches!(lookup, Lookup::Unknown), "{lookup:?}");
    }
    assert_eq!(rig.loader.calls(), 1, "one read for forty requests");
    assert_eq!(left(&rates), 10, "one unit for one read");
}

#[tokio::test(start_paused = true)]
async fn the_next_waiter_takes_over_from_a_holder_cancelled_in_the_slot_queue() {
    let rig = Rig::limited(1, 0);
    let rates = Arc::new(RateLimits::default());
    let delay = std::time::Duration::from_millis(100);
    rig.loader.set(Reply::SlowUnknown(delay));
    // An ungated load of another key holds the only slot for 100 ms.
    let slot = {
        let rig = rig.clone();
        tokio::spawn(async move { rig.core.lookup(&public(999)).await })
    };
    settle().await;
    let spawn = || {
        let (rig, rates) = (rig.clone(), rates.clone());
        tokio::spawn(async move { rig.core.lookup_gated(&public(1), &gate(&rates)).await })
    };
    let holder = spawn();
    settle().await;
    let waiter = spawn();
    settle().await;
    tokio::time::advance(std::time::Duration::from_millis(20)).await;
    holder.abort();
    assert!(holder.await.expect_err("aborted").is_cancelled());
    assert!(matches!(waiter.await.expect("waiter"), Lookup::Unknown));
    slot.await.expect("slot");
    assert_eq!(
        rig.loader.calls(),
        2,
        "the slot holder and one read of the key"
    );
    assert_eq!(left(&rates), 10, "the read of the key spent its one unit");
}
