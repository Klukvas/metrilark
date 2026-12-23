//! Overload protection (ADR-0009 «HTTP», ADR-0002 §10): no free slot at arrival
//! or the safety-net timeout answer 503 `load_shed`, class 5 s ± 20 %.
use super::{super::*, recorder::CounterLog, support::*};
use crate::{
    SourceClass,
    journal::{
        WriteError, WriteOutput,
        fake::{Fault, Gate},
    },
    retry::FixedJitter,
    validation::BODY_LIMIT,
};
use axum::{body::Body, http::Request};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;

/// Class 5 s ± 20 % at the three jitter positions.
const TRANSIENT: [(FixedJitter, &str); 3] = [
    (FixedJitter::Lowest, "4"),
    (FixedJitter::Center, "5"),
    (FixedJitter::Highest, "6"),
];
const SHED: [(&str, &str); 2] = [("status", "503"), ("reason", "load_shed")];

fn protected<W: JournalWriter + 'static>(writer: Arc<W>, config: HttpConfig) -> axum::Router {
    let control = Arc::new(fake::FakeControlPlane::new(
        now(),
        Lookup::Resolved(resolved(SourceClass::TrustedServer)),
    ));
    ingest_router_with_config(writer, control, ring(), config).expect("router")
}
fn limited(jitter: FixedJitter, max_in_flight: usize) -> HttpConfig {
    HttpConfig {
        retry_jitter: Arc::new(jitter),
        max_in_flight,
        ..HttpConfig::default()
    }
}
fn trusted(event_id: &str) -> Request<Body> {
    let mut payload = event();
    payload["event_id"] = json!(event_id);
    request(SourceClass::TrustedServer, payload.to_string())
}
fn assert_shed(status: u16, headers: &axum::http::HeaderMap, body: &Value, expected: &str) {
    assert_eq!(status, 503);
    assert_eq!(body["code"], "temporarily_unavailable");
    assert_eq!(headers["retry-after"], expected);
}

#[tokio::test]
async fn a_request_without_a_free_slot_is_shed_and_the_slot_returns_after_the_holder() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    for (jitter, expected) in TRANSIENT {
        let writer = Arc::new(Writer::new());
        let gate = Arc::new(Gate::default());
        writer.journal.fault_next(Fault {
            before_locks: Some(gate.clone()),
            ..Fault::default()
        });
        let app = protected(writer.clone(), limited(jitter, 1));
        let holder = {
            let app = app.clone();
            tokio::spawn(async move { call(&app, trusted(ID)).await })
        };
        gate.entered().await;
        let (status, headers, body) = call(&app, trusted(ID)).await;
        assert_shed(status, &headers, &body, expected);
        // The fallback sits behind the same limit: no route escapes it.
        let stray = Request::builder()
            .uri("/v1/elsewhere")
            .body(Body::empty())
            .expect("request");
        let (status, headers, body) = call(&app, stray).await;
        assert_shed(status, &headers, &body, expected);
        assert_eq!(writer.calls(), 1);
        gate.release();
        let (status, _, body) = holder.await.expect("holder");
        assert_eq!(
            (status, &body["results"][0]["status"]),
            (202, &json!("accepted"))
        );
        let next = "019a0015-0000-7000-8000-000000000002";
        assert_eq!(call(&app, trusted(next)).await.0, 202);
        assert_eq!(writer.calls(), 2);
    }
    assert_eq!(recorder.total("ingest_responses_total", &SHED), 6);
    let accepted = [("status", "202"), ("reason", "ok")];
    assert_eq!(recorder.total("ingest_responses_total", &accepted), 6);
}

/// A request dropped half-way (its client went away) gives its slot back.
#[tokio::test]
async fn a_dropped_request_gives_its_slot_back() {
    let writer = Arc::new(Writer::new());
    let gate = Arc::new(Gate::default());
    writer.journal.fault_next(Fault {
        before_locks: Some(gate.clone()),
        ..Fault::default()
    });
    let app = protected(writer.clone(), limited(FixedJitter::Center, 1));
    let holder = {
        let app = app.clone();
        tokio::spawn(async move { call(&app, trusted(ID)).await })
    };
    gate.entered().await;
    assert_eq!(call(&app, trusted(ID)).await.0, 503, "the slot is taken");
    holder.abort();
    assert!(holder.await.expect_err("aborted").is_cancelled());
    let next = "019a0015-0000-7000-8000-000000000002";
    assert_eq!(call(&app, trusted(next)).await.0, 202);
}

/// Panics on its first write, accepts afterwards.
struct PanicsOnce {
    inner: Writer,
    armed: std::sync::atomic::AtomicBool,
}
impl JournalWriter for PanicsOnce {
    async fn write(&self, input: WriteInput) -> Result<WriteOutput, WriteError> {
        let first = self.armed.swap(false, std::sync::atomic::Ordering::SeqCst);
        assert!(!first, "scripted writer panic");
        self.inner.write(input).await
    }
}

/// A request that panicked inside the handler gives its slot back too.
#[tokio::test]
async fn a_panicking_request_gives_its_slot_back() {
    let writer = Arc::new(PanicsOnce {
        inner: Writer::new(),
        armed: std::sync::atomic::AtomicBool::new(true),
    });
    let app = protected(writer.clone(), limited(FixedJitter::Center, 1));
    let panicking = {
        let app = app.clone();
        tokio::spawn(async move { call(&app, trusted(ID)).await })
    };
    assert!(panicking.await.expect_err("panicked").is_panic());
    assert_eq!(call(&app, trusted(ID)).await.0, 202);
    assert_eq!(writer.inner.calls(), 1);
}

/// Never answers: the request can end only through the safety net.
struct Hung;
impl JournalWriter for Hung {
    async fn write(&self, _: WriteInput) -> Result<WriteOutput, WriteError> {
        std::future::pending().await
    }
}

#[tokio::test(start_paused = true)]
async fn the_safety_net_timeout_answers_like_a_shed_request() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    for (jitter, expected) in TRANSIENT {
        let config = HttpConfig {
            request_timeout: Duration::from_secs(2),
            ..limited(jitter, 1)
        };
        let app = protected(Arc::new(Hung), config);
        let started = Instant::now();
        let (status, headers, body) = call(&app, trusted(ID)).await;
        assert_shed(status, &headers, &body, expected);
        assert_eq!(started.elapsed(), Duration::from_secs(2));
        // The timed-out request gave its slot back.
        let (status, headers, body) = call(&app, trusted(ID)).await;
        assert_shed(status, &headers, &body, expected);
        assert_eq!(started.elapsed(), Duration::from_secs(4));
    }
    assert_eq!(recorder.total("ingest_responses_total", &SHED), 6);
}

#[test]
fn defaults_leave_room_for_the_body_budget_and_outlast_every_phase_deadline() {
    let config = HttpConfig::default();
    assert_eq!(config.max_in_flight, 256);
    assert_eq!(config.request_timeout, Duration::from_secs(36));
    // 128 bodies exhaust the budget; a limit at or below it would make
    // `BodyBudget` unreachable.
    let bodies = INFLIGHT_BODY_BYTES / BODY_LIMIT;
    assert_eq!(bodies, 128);
    assert!(config.max_in_flight > bodies);
    // Lookup, body, lookup after the body, ACK deadline.
    let phases = Duration::from_millis(500)
        + BODY_TIMEOUT
        + Duration::from_millis(500)
        + Duration::from_secs(25);
    assert_eq!(phases, Duration::from_secs(34));
    assert!(config.request_timeout > phases);
}
