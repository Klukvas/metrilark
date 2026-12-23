//! Pending primary calls occupy burst capacity without becoming failed debt.
use super::super::control::DiagnosticLookup;
use super::{
    super::*,
    diagnostic_limits::{ENVIRONMENT_MISMATCH, KNOWN, token_request},
    support::*,
};
use crate::{SourceClass, retry::FixedJitter};
use axum::{Router, body::Body};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{sync::Semaphore, task::JoinHandle};

struct Delayed {
    base: fake::FakeControlPlane,
    calls: AtomicUsize,
    gate: Semaphore,
    result: Mutex<DiagnosticLookup>,
}
impl ControlPlane for Delayed {
    async fn lookup(&self, credential: &Credential) -> Lookup {
        self.base.lookup(credential).await
    }
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        self.base.now()
    }
    async fn diagnostic_token_lookup(
        &self,
        _: [u8; 32],
        _: &crate::journal::AuthorizedTenant,
    ) -> DiagnosticLookup {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.gate.acquire().await.expect("gate").forget();
        *self.result.lock().unwrap()
    }
}
fn harness(result: DiagnosticLookup) -> (Router, Arc<Delayed>) {
    let control = Arc::new(Delayed {
        base: fake::FakeControlPlane::new(
            now(),
            Lookup::Resolved(resolved(SourceClass::TrustedServer)),
        ),
        calls: AtomicUsize::new(0),
        gate: Semaphore::new(0),
        result: Mutex::new(result),
    });
    let config = HttpConfig {
        retry_jitter: Arc::new(FixedJitter::Center),
        ..HttpConfig::default()
    };
    let router =
        ingest_router_with_config(Arc::new(Writer::new()), control.clone(), ring(), config)
            .unwrap();
    (router, control)
}
type Pending = JoinHandle<(u16, axum::http::HeaderMap, serde_json::Value)>;
async fn start(router: &Router, control: &Delayed, address: &str) -> Pending {
    let before = control.calls.load(Ordering::SeqCst);
    let router = router.clone();
    let token = crate::ids::encode_public("prod", "dt", &[7; 16]).unwrap();
    let address = address.to_owned();
    let task =
        tokio::spawn(
            async move { call(&router, token_request(&token, &address, Body::empty())).await },
        );
    while control.calls.load(Ordering::SeqCst) == before {
        if task.is_finished() {
            panic!("request exited before diagnostic lookup: {:?}", task.await);
        }
        tokio::task::yield_now().await;
    }
    task
}
async fn invalid(
    router: &Router,
    prefix: usize,
) -> (u16, axum::http::HeaderMap, serde_json::Value) {
    call(
        router,
        token_request("invalid", &format!("192.0.{prefix}.1:12"), Body::empty()),
    )
    .await
}
#[tokio::test(start_paused = true)]
async fn pending_same_prefix_blocks_third_before_primary_and_releases_known_and_stub() {
    for result in [KNOWN, DiagnosticLookup::NotImplemented] {
        let (router, control) = harness(result);
        let first = start(&router, &control, "192.0.2.1:12").await;
        let second = start(&router, &control, "192.0.2.2:12").await;
        let token = crate::ids::encode_public("prod", "dt", &[8; 16]).unwrap();
        let (status, headers, body) = call(
            &router,
            token_request(&token, "192.0.2.9:12", Body::empty()),
        )
        .await;
        assert_eq!(status, 429);
        assert_eq!(headers["retry-after"], "82");
        assert_eq!(body["scope"], "ip_prefix");
        assert_eq!(control.calls.load(Ordering::SeqCst), 2);
        control.gate.add_permits(2);
        assert_eq!(first.await.unwrap().0, 400);
        assert_eq!(second.await.unwrap().0, 400);
        let next = start(&router, &control, "192.0.2.3:12").await;
        control.gate.add_permits(1);
        assert_eq!(next.await.unwrap().0, 400);
    }
}
#[tokio::test(start_paused = true)]
async fn pending_service_burst_blocks_fifty_sixth_before_primary() {
    let (router, control) = harness(KNOWN);
    let mut tasks = Vec::new();
    for prefix in 0..55 {
        tasks.push(start(&router, &control, &format!("192.0.{prefix}.1:12")).await);
    }
    let token = crate::ids::encode_public("prod", "dt", &[8; 16]).unwrap();
    let (status, headers, body) = call(
        &router,
        token_request(&token, "203.0.113.1:12", Body::empty()),
    )
    .await;
    assert_eq!(status, 503);
    assert_eq!(headers["retry-after"], "5");
    assert_eq!(body["code"], "temporarily_unavailable");
    assert_eq!(control.calls.load(Ordering::SeqCst), 55);
    control.gate.add_permits(55);
    for task in tasks {
        assert_eq!(task.await.unwrap().0, 400);
    }
    let next = start(&router, &control, "203.0.113.1:12").await;
    control.gate.add_permits(1);
    assert_eq!(next.await.unwrap().0, 400);
}
#[tokio::test(start_paused = true)]
async fn timeout_and_unavailable_release_pending_capacity_without_spending() {
    let (router, control) = harness(DiagnosticLookup::Unavailable);
    let first = start(&router, &control, "192.0.2.1:12").await;
    let second = start(&router, &control, "192.0.2.2:12").await;
    control.gate.add_permits(1);
    assert_eq!(first.await.unwrap().0, 503);
    tokio::time::advance(std::time::Duration::from_millis(500)).await;
    assert_eq!(second.await.unwrap().0, 503, "CP timeout");
    let next = start(&router, &control, "192.0.2.4:12").await;
    control.gate.add_permits(1);
    assert_eq!(next.await.unwrap().0, 503);
    assert_eq!(invalid(&router, 2).await.0, 400);
    assert_eq!(invalid(&router, 2).await.0, 400);
    assert_eq!(invalid(&router, 2).await.0, 429);
}
#[tokio::test(start_paused = true)]
async fn cancelled_primary_search_spends_the_failure_budget() {
    // A finished search for this token would release its reservation.
    let (router, control) = harness(KNOWN);
    let first = start(&router, &control, "192.0.2.1:12").await;
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    assert_eq!(invalid(&router, 2).await.0, 400);
    let (status, _, body) = invalid(&router, 2).await;
    assert_eq!(status, 429, "the disconnect was not a free probe");
    assert_eq!(body["scope"], "ip_prefix");
    assert_eq!(control.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test(start_paused = true)]
async fn completing_slow_known_after_refill_does_not_refund_another_failure() {
    let (router, control) = harness(KNOWN);
    let known = start(&router, &control, "203.0.113.1:12").await;
    for prefix in 0..54 {
        assert_eq!(invalid(&router, prefix).await.0, 400);
    }
    assert_eq!(invalid(&router, 100).await.0, 503);
    tokio::time::advance(std::time::Duration::from_millis(200)).await;
    assert_eq!(invalid(&router, 101).await.0, 400);
    assert_eq!(invalid(&router, 102).await.0, 503);
    control.gate.add_permits(1);
    assert_eq!(known.await.unwrap().0, 400);
    assert_eq!(invalid(&router, 103).await.0, 400);
    assert_eq!(
        invalid(&router, 104).await.0,
        503,
        "known completion releases pending only"
    );
}

#[tokio::test(start_paused = true)]
async fn delayed_unknown_and_binding_mismatch_convert_pending_to_completed_failures() {
    for result in [DiagnosticLookup::Unknown, ENVIRONMENT_MISMATCH] {
        let (router, control) = harness(result);
        let first = start(&router, &control, "192.0.2.1:12").await;
        let second = start(&router, &control, "192.0.2.2:12").await;
        control.gate.add_permits(2);
        assert_eq!(first.await.unwrap().0, 400);
        assert_eq!(second.await.unwrap().0, 400);
        let (status, headers, body) = invalid(&router, 2).await;
        assert_eq!(status, 429);
        assert_eq!(headers["retry-after"], "82");
        assert_eq!(body["scope"], "ip_prefix");
        assert_eq!(control.calls.load(Ordering::SeqCst), 2);
    }
}
