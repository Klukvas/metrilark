//! The failed-search gate of backend keys through the real adapter core and
//! its caches (ADR-0004 п. 5, SEC-01): only a primary "unknown" spends it, a
//! cache hit never reaches it.
use super::fakes::{Reply, Rig};
use super::{backend, public};
use crate::admission::{FailedLookupRefusal, PublicIdGate, RateLimits};
use crate::http::tests::support::{BACKEND, Writer, call, event, ring};
use crate::http::{
    ControlPlane, EVENTS_PATH, HttpConfig, Lookup, ProjectState, ingest_router_with_config,
};
use axum::{Router, body::Body, extract::ConnectInfo, http::Request};
use std::net::SocketAddr;
use std::sync::Arc;

const ADDRESS: &str = "192.0.2.1";
/// 20 * 1.1 / 2 with the live count unknown.
const BURST: usize = 11;

fn gate(rates: &Arc<RateLimits>) -> PublicIdGate {
    PublicIdGate::backend(rates.clone(), Some(ADDRESS.parse().unwrap()), None)
}

/// Distinct unknown keys answered "unknown" before the gate refuses.
async fn misses(rig: &Rig, gate: &PublicIdGate, from: u32) -> usize {
    rig.loader.set(Reply::Unknown);
    let mut unknown = 0;
    for key in from..from + 200 {
        match rig.core.lookup_gated(&backend(key), gate).await {
            Lookup::Unknown => unknown += 1,
            Lookup::Limited(FailedLookupRefusal::Prefix(_)) => return unknown,
            other => panic!("{other:?}"),
        }
    }
    panic!("the gate never closed");
}

#[tokio::test(start_paused = true)]
async fn a_negative_cache_hit_neither_consults_nor_charges_the_gate() {
    let rig = Rig::new();
    let rates = Arc::new(RateLimits::default());
    let gate = gate(&rates);
    rig.loader.set(Reply::Unknown);
    assert!(matches!(
        rig.core.lookup_gated(&backend(1), &gate).await,
        Lookup::Unknown
    ));
    for _ in 0..100 {
        assert!(matches!(
            rig.core.lookup_gated(&backend(1), &gate).await,
            Lookup::Unknown
        ));
    }
    assert_eq!(rig.loader.calls(), 1, "one search for a hundred and one");
    assert_eq!(misses(&rig, &gate, 100).await, BURST - 1);
}

#[tokio::test(start_paused = true)]
async fn a_positive_cache_hit_succeeds_while_the_gate_is_empty() {
    let rig = Rig::new();
    let rates = Arc::new(RateLimits::default());
    let gate = gate(&rates);
    assert!(matches!(
        rig.core.lookup_gated(&backend(1), &gate).await,
        Lookup::Resolved(_)
    ));
    assert_eq!(misses(&rig, &gate, 100).await, BURST);
    let searches = rig.loader.calls();
    assert!(matches!(
        rig.core.lookup_gated(&backend(1), &gate).await,
        Lookup::Resolved(_)
    ));
    assert!(matches!(
        rig.core.lookup_gated(&backend(2), &gate).await,
        Lookup::Limited(FailedLookupRefusal::Prefix(_))
    ));
    assert_eq!(rig.loader.calls(), searches, "neither sent a read");
}

#[tokio::test(start_paused = true)]
async fn successful_and_failed_reads_never_spend_the_gate() {
    let rig = Rig::new();
    let rates = Arc::new(RateLimits::default());
    let gate = gate(&rates);
    for key in 0..40 {
        assert!(matches!(
            rig.core.lookup_gated(&backend(key), &gate).await,
            Lookup::Resolved(_)
        ));
    }
    rig.loader.set(Reply::Fail);
    for key in 100..140 {
        assert!(matches!(
            rig.core.lookup_gated(&backend(key), &gate).await,
            Lookup::Unavailable
        ));
    }
    assert_eq!(misses(&rig, &gate, 1000).await, BURST);
}

#[tokio::test(start_paused = true)]
async fn the_backend_gate_has_buckets_of_its_own() {
    let rig = Rig::new();
    let rates = Arc::new(RateLimits::default());
    let ip = Some(ADDRESS.parse().unwrap());
    let public_gate = PublicIdGate::new(rates.clone(), ip, None);
    rig.loader.set(Reply::Unknown);
    while public_gate.reserve().map(|permit| permit.failed()).is_ok() {}
    assert!(matches!(
        rig.core.lookup_gated(&public(1), &public_gate).await,
        Lookup::Limited(_)
    ));
    assert_eq!(misses(&rig, &gate(&rates), 0).await, BURST);
}

/// The real router over the real adapter core: the known key is in its cache.
struct Stack {
    router: Router,
    loader: Arc<super::fakes::FakeLoader>,
}
impl Stack {
    fn new(shape: impl FnOnce(&mut crate::http::Resolved)) -> Self {
        let rig = Rig::new();
        rig.loader.shape(shape);
        rig.loader.set(Reply::Only(BACKEND.to_owned()));
        let Rig { core, loader, .. } = rig;
        let router = ingest_router_with_config(
            Arc::new(Writer::new()),
            Arc::new(core),
            ring(),
            HttpConfig::default(),
        )
        .expect("router");
        Self { router, loader }
    }
    async fn post(&self, bearer: &str, address: &str) -> u16 {
        let mut request = Request::builder()
            .method("POST")
            .uri(EVENTS_PATH)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {bearer}"))
            .body(Body::from(event().to_string()))
            .expect("request");
        request
            .extensions_mut()
            .insert(ConnectInfo(address.parse::<SocketAddr>().expect("address")));
        call(&self.router, request).await.0
    }
    /// Credential-less requests: 401, each debits 0a of the prefix (burst 550
    /// with the live count known).
    async fn empty_zero_a(&self, address: &str) {
        for _ in 0..600 {
            let mut bare = Request::builder()
                .method("POST")
                .uri(EVENTS_PATH)
                .body(Body::empty())
                .expect("request");
            bare.extensions_mut()
                .insert(ConnectInfo(address.parse::<SocketAddr>().expect("address")));
            assert_eq!(call(&self.router, bare).await.0, 401);
        }
    }
}
/// A well-formed backend key (valid checksum) no project owns: the last body
/// digit of the known one changes.
fn unknown_key(index: u32) -> String {
    const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let (prefix, payload) = BACKEND.split_at(12);
    let mut body = payload.as_bytes()[..43].to_vec();
    body[42] = BASE62[index as usize];
    let crc = !body.iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |value, _| {
            (value >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(value & 1))
        })
    });
    let checksum: String = (0..6)
        .scan(crc, |rest, _| {
            let digit = BASE62[(*rest % 62) as usize] as char;
            *rest /= 62;
            Some(digit)
        })
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!(
        "{prefix}{}{checksum}",
        String::from_utf8(body).expect("ascii")
    )
}

#[tokio::test(start_paused = true)]
async fn a_cached_key_is_served_from_a_prefix_with_an_empty_zero_a_bucket() {
    let stack = Stack::new(|_| {});
    assert_eq!(stack.post(BACKEND, "198.51.100.1:1").await, 202);
    stack.empty_zero_a("192.0.2.1:1").await;
    // 300 successes from the flooded /24: served, and not charged either.
    for _ in 0..300 {
        assert_eq!(stack.post(BACKEND, "192.0.2.77:1").await, 202);
    }
    assert_eq!(stack.loader.calls(), 1, "the cache answered every one");
}

#[tokio::test(start_paused = true)]
async fn a_cached_revoked_key_still_answers_410_and_an_uncached_one_is_refused() {
    let stack = Stack::new(|record| record.project_state = ProjectState::Deleted);
    assert_eq!(stack.post(BACKEND, "198.51.100.1:1").await, 410);
    stack.empty_zero_a("192.0.2.1:1").await;
    assert_eq!(stack.post(BACKEND, "192.0.2.77:1").await, 410);
    let reads = stack.loader.calls();
    assert_eq!(stack.post(&unknown_key(1), "192.0.2.77:1").await, 429);
    assert_eq!(stack.loader.calls(), reads, "no primary read");
    // Another prefix still searches.
    assert_eq!(stack.post(&unknown_key(2), "203.0.113.1:1").await, 401);
    assert_eq!(stack.loader.calls(), reads + 1);
}

#[tokio::test(start_paused = true)]
async fn a_full_prefix_table_and_an_empty_overflow_bucket_do_not_refuse_a_cached_key() {
    let rig = Rig::new();
    let rates = Arc::new(RateLimits::with_capacity(1));
    // One resident prefix fills the table; the rest share the overflow bucket.
    rates
        .request(Some("192.0.2.1".parse().unwrap()), None)
        .unwrap();
    let mut other = 0u16;
    while rates
        .request(
            Some(std::net::Ipv4Addr::new(10, (other >> 8) as u8, other as u8, 1).into()),
            None,
        )
        .is_ok()
    {
        other += 1;
    }
    let ip = Some("203.0.113.9".parse().unwrap());
    assert!(rates.request_would_pass(ip, None).is_err(), "the lever");
    let gate = PublicIdGate::backend(rates.clone(), ip, None);
    let known = backend(1);
    rig.core.lookup(&known).await;
    for _ in 0..50 {
        assert!(matches!(
            rig.core.lookup_gated(&known, &gate).await,
            Lookup::Resolved(_)
        ));
    }
    assert!(matches!(
        rig.core.lookup_gated(&backend(2), &gate).await,
        Lookup::Limited(FailedLookupRefusal::Prefix(_))
    ));
    assert_eq!(rig.loader.calls(), 1, "only the warm-up read");
}
