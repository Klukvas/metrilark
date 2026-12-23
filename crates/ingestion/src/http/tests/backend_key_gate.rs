//! Backend keys before the lookup (ADR-0004 п. 5, SEC-01): the exhausted 0a
//! bucket answers without a read, the failed-lookup gate stops a stream of
//! unknown keys, and a valid key is never charged.
use super::{super::*, support::*};
use crate::SourceClass;
use axum::{body::Body, extract::ConnectInfo, http::Request};
use std::net::SocketAddr;

/// n_live is unknown in these tests: every nominal value times 1.1 / 2.
const PREFIX_BURST: usize = 11;
const ZERO_BUDGET_REQUESTS: usize = 275;

fn peer(mut request: Request<Body>, address: &str) -> Request<Body> {
    request
        .extensions_mut()
        .insert(ConnectInfo(address.parse::<SocketAddr>().unwrap()));
    request
}
async fn backend(h: &Harness, address: &str) -> (u16, axum::http::HeaderMap, serde_json::Value) {
    call(
        &h.router,
        peer(
            request(SourceClass::TrustedServer, event().to_string()),
            address,
        ),
    )
    .await
}
/// A request without credentials: 401, and it debits 0a like any erroneous one.
async fn anonymous(h: &Harness, address: &str) -> u16 {
    let bare = Request::builder()
        .method("POST")
        .uri(EVENTS_PATH)
        .body(Body::empty())
        .unwrap();
    call(&h.router, peer(bare, address)).await.0
}
async fn empty_zero_a(h: &Harness, address: &str) {
    for _ in 0..ZERO_BUDGET_REQUESTS {
        assert_eq!(anonymous(h, address).await, 401);
    }
}

#[tokio::test(start_paused = true)]
async fn exhausted_zero_a_refuses_a_backend_key_before_the_lookup() {
    let h = Harness::new(SourceClass::TrustedServer);
    empty_zero_a(&h, "192.0.2.1:1").await;
    assert_eq!(h.control.lookups(), 0);
    let (status, headers, body) = backend(&h, "192.0.2.1:1").await;
    assert_eq!(status, 429);
    assert_eq!(body["code"], "rate_limited");
    assert_eq!(body["scope"], "ip_prefix");
    assert!(headers.contains_key("retry-after"));
    assert_eq!(h.control.lookups(), 0, "no lookup for an empty 0a bucket");
    assert_eq!(h.writer.calls(), 0);
    // Another prefix is not affected.
    assert_eq!(backend(&h, "198.51.100.1:1").await.0, 202);
    assert_eq!(h.control.lookups(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_valid_key_is_served_and_never_charged_to_zero_a() {
    let h = Harness::new(SourceClass::TrustedServer);
    // More successes than the whole 0a burst: a charge would have emptied it.
    for _ in 0..ZERO_BUDGET_REQUESTS + 25 {
        assert_eq!(backend(&h, "192.0.2.1:1").await.0, 202);
    }
    for _ in 0..ZERO_BUDGET_REQUESTS - 25 {
        assert_eq!(anonymous(&h, "192.0.2.1:1").await, 401);
    }
}

#[tokio::test(start_paused = true)]
async fn unknown_keys_stop_reaching_the_lookup_when_the_gate_closes() {
    let h = Harness::new(SourceClass::TrustedServer);
    h.control.set_lookup(Lookup::Unknown);
    for _ in 0..PREFIX_BURST {
        assert_eq!(backend(&h, "192.0.2.1:1").await.0, 401);
    }
    assert_eq!(h.control.lookups(), PREFIX_BURST);
    for _ in 0..50 {
        let (status, _, body) = backend(&h, "192.0.2.1:1").await;
        assert_eq!(status, 429);
        assert_eq!(body["scope"], "ip_prefix");
    }
    assert_eq!(
        h.control.lookups(),
        PREFIX_BURST,
        "a closed gate sends no lookup and holds no slot"
    );
}

#[tokio::test(start_paused = true)]
async fn the_gate_reopens_as_its_bucket_refills() {
    let h = Harness::new(SourceClass::TrustedServer);
    h.control.set_lookup(Lookup::Unknown);
    for _ in 0..PREFIX_BURST {
        backend(&h, "192.0.2.1:1").await;
    }
    assert_eq!(backend(&h, "192.0.2.1:1").await.0, 429);
    // 60 an hour times 1.1 / 2: one search per two minutes.
    tokio::time::advance(std::time::Duration::from_secs(120)).await;
    assert_eq!(backend(&h, "192.0.2.1:1").await.0, 401);
    assert_eq!(h.control.lookups(), PREFIX_BURST + 1);
    assert_eq!(backend(&h, "192.0.2.1:1").await.0, 429);
}

#[tokio::test(start_paused = true)]
async fn one_callers_failures_do_not_block_a_valid_key_of_another_prefix() {
    let h = Harness::new(SourceClass::TrustedServer);
    h.control.set_lookup(Lookup::Unknown);
    for _ in 0..PREFIX_BURST + 5 {
        backend(&h, "192.0.2.1:1").await;
    }
    assert_eq!(backend(&h, "192.0.2.1:1").await.0, 429);
    h.update(h.resolved.clone());
    assert_eq!(backend(&h, "198.51.100.1:1").await.0, 202);
    // The same /24 shares the prefix bucket: accepted residual risk (b).
    assert_eq!(backend(&h, "192.0.2.77:1").await.0, 429);
}

#[tokio::test(start_paused = true)]
async fn many_prefixes_drain_the_service_bucket_into_503() {
    let h = Harness::new(SourceClass::TrustedServer);
    h.control.set_lookup(Lookup::Unknown);
    let mut refused = None;
    for index in 0..200u32 {
        let address = format!("10.{}.{}.1:1", index / 256, index % 256);
        let (status, _, body) = backend(&h, &address).await;
        if status != 401 {
            refused = Some((index, status, body));
            break;
        }
    }
    let (index, status, body) = refused.expect("the service bucket ran out");
    assert_eq!(status, 503);
    assert_eq!(body["code"], "temporarily_unavailable");
    assert_eq!(index, 27, "50 times 1.1 / 2, rounded down");
    assert_eq!(h.control.lookups(), 27);
}
