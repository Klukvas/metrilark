//! Outcome counting through the real router, without a control plane:
//! the counters are drained by a recording sink.
use super::{super::*, limits::scripted, support::*};
use crate::{SourceClass, retry::FixedJitter};
use axum::{
    Router,
    body::Body,
    http::{HeaderValue, Request},
};
use chrono::{DateTime, Utc};
use outcome::{
    FlushKind, Flushed, HourlyRow, LastRow, Outcome, OutcomeCounters, OutcomeReport,
    OutcomeReporter, OutcomeSink, ReportError,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, atomic::Ordering},
};

pub(super) mod flush;

/// Records every call; answers from a script, then `Ok`. Optionally hangs.
#[derive(Default)]
pub(super) struct RecordingSink {
    pub calls: Mutex<Vec<(String, OutcomeReport)>>,
    pub script: Mutex<VecDeque<Result<(), ReportError>>>,
    pub hang: bool,
    /// Every report takes this long (tokio time).
    pub delay: Option<std::time::Duration>,
    pub notify: Option<tokio::sync::mpsc::UnboundedSender<OutcomeReport>>,
}
impl RecordingSink {
    pub fn scripted(results: Vec<Result<(), ReportError>>) -> Self {
        Self {
            script: Mutex::new(results.into()),
            ..Self::default()
        }
    }
    pub fn reports(&self) -> Vec<OutcomeReport> {
        let calls = self.calls.lock().expect("calls");
        calls.iter().map(|(_, report)| report.clone()).collect()
    }
}
impl OutcomeSink for RecordingSink {
    async fn report(&self, instance_id: &str, report: &OutcomeReport) -> Result<(), ReportError> {
        self.calls
            .lock()
            .expect("calls")
            .push((instance_id.to_owned(), report.clone()));
        if let Some(notify) = &self.notify {
            notify.send(report.clone()).expect("listener");
        }
        if self.hang {
            std::future::pending::<()>().await;
        }
        if let Some(delay) = self.delay {
            tokio::time::sleep(delay).await;
        }
        let next = self.script.lock().expect("script").pop_front();
        next.unwrap_or(Ok(()))
    }
}

struct Counted {
    router: Router,
    control: Arc<fake::FakeControlPlane>,
    counters: Arc<OutcomeCounters>,
}
fn counted(resolved: Resolved) -> Counted {
    let counters = Arc::new(OutcomeCounters::new());
    let control = Arc::new(fake::FakeControlPlane::new(
        now(),
        Lookup::Resolved(resolved),
    ));
    let config = HttpConfig {
        retry_jitter: Arc::new(FixedJitter::Center),
        outcomes: Some(counters.clone()),
        ..HttpConfig::default()
    };
    let router =
        ingest_router_with_config(Arc::new(Writer::new()), control.clone(), ring(), config)
            .expect("router");
    Counted {
        router,
        control,
        counters,
    }
}
async fn send(router: &Router, body: Value) -> (u16, Value) {
    let (status, _, body) = call(
        router,
        request(SourceClass::TrustedServer, body.to_string()),
    )
    .await;
    (status, body)
}
/// Everything the counters hold, as one full report at the fixture clock.
async fn drain(counters: &Arc<OutcomeCounters>) -> OutcomeReport {
    let sink = Arc::new(RecordingSink::default());
    let reporter =
        OutcomeReporter::new(counters.clone(), sink.clone(), "ingest-a").expect("instance");
    assert_eq!(
        reporter.flush(FlushKind::Full, now()).await,
        Flushed::Reported
    );
    sink.reports().pop().expect("one report")
}
fn trusted_scope() -> outcome::OutcomeScope {
    outcome::OutcomeScope::of(&resolved(SourceClass::TrustedServer).tenant)
}
fn row(outcome: Outcome, events: u64) -> HourlyRow {
    HourlyRow {
        scope: trusted_scope(),
        hour_utc: now(),
        outcome,
        events,
    }
}
fn last(accepted: Option<DateTime<Utc>>, rejected: Option<Outcome>) -> LastRow {
    LastRow {
        scope: trusted_scope(),
        last_accepted_at: accepted,
        last_rejected_at: rejected.map(|_| now()),
        last_reject_code: rejected,
    }
}
fn batch(events: Vec<Value>) -> Value {
    json!({"batch_id": "b1", "events": events})
}
fn event_with(id: &str) -> Value {
    json!({"schema_version":1,"event_id":id,"name":"purchase","occurred_at":now()})
}

#[tokio::test]
async fn batch_counts_accepted_and_rejected_but_not_duplicate_or_conflict() {
    let h = counted(resolved(SourceClass::TrustedServer));
    let mut invalid = event();
    invalid["name"] = json!("bad name");
    let mut old = event_with("019a0015-0000-7000-8000-000000000009");
    old["occurred_at"] = json!(now() - chrono::Duration::days(400));
    let mut conflict = event();
    conflict["name"] = json!("other");
    let body = batch(vec![invalid, event(), event(), conflict, old]);
    let (status, body) = send(&h.router, body).await;
    assert_eq!(status, 202);
    let statuses: Vec<_> = body["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|result| (result["status"].clone(), result["code"].clone()))
        .collect();
    assert_eq!(statuses[2].0, "duplicate");
    assert_eq!(statuses[3].0, "conflict");
    assert_eq!(statuses[4], (json!("rejected"), json!("event_too_old")));
    let report = drain(&h.counters).await;
    assert_eq!(
        report.hourly,
        vec![
            row(Outcome::Accepted, 1),
            row(Outcome::EventTooOld, 1),
            row(Outcome::InvalidPayload, 1),
        ]
    );
    // The last rejected event by index names the reject code.
    assert_eq!(
        report.last,
        vec![last(Some(now()), Some(Outcome::EventTooOld))]
    );
}

/// ADR-0011: «accepted» and «last accepted» of the diagnostics screen are
/// about events. An accepted engagement signal moves neither; a refused one is
/// shown like any refusal.
#[tokio::test]
async fn an_accepted_engagement_signal_is_not_an_accepted_event() {
    let h = counted(resolved(SourceClass::PublicBrowser));
    let post = async |body: Value| {
        let request = request(SourceClass::PublicBrowser, body.to_string());
        call(&h.router, request).await.0
    };
    let signal = |n: u8, engaged_ms: i64| {
        json!({
            "schema_version": 1,
            "event_id": format!("019a0015-0000-7000-8000-00000000010{n}"),
            "name": "engagement",
            "occurred_at": now(),
            "pageview_id": "019a0015-0000-7000-8000-000000000100",
            "engaged_ms": engaged_ms,
        })
    };
    let scope = outcome::OutcomeScope::of(&resolved(SourceClass::PublicBrowser).tenant);
    assert_eq!(post(signal(1, 1_000)).await, 202);
    assert_eq!(drain(&h.counters).await, OutcomeReport::default());
    assert_eq!(post(signal(2, -1)).await, 400);
    assert_eq!(
        post(event_with("019a0015-0000-7000-8000-000000000109")).await,
        202
    );
    let report = drain(&h.counters).await;
    let counted = [Outcome::Accepted, Outcome::InvalidPayload].map(|outcome| HourlyRow {
        scope,
        ..row(outcome, 1)
    });
    assert_eq!(report.hourly, counted);
}

#[tokio::test]
async fn single_event_rejection_counts_its_code_and_duplicates_count_nothing() {
    let h = counted(resolved(SourceClass::TrustedServer));
    let mut invalid = event();
    invalid["name"] = json!("bad name");
    assert_eq!(send(&h.router, invalid).await.0, 400);
    assert_eq!(send(&h.router, event()).await.0, 202);
    assert_eq!(send(&h.router, event()).await.0, 202);
    let report = drain(&h.counters).await;
    assert_eq!(
        report.hourly,
        vec![row(Outcome::Accepted, 1), row(Outcome::InvalidPayload, 1)]
    );
}

#[tokio::test]
async fn pause_before_the_body_counts_one_event() {
    let h = counted(Resolved {
        ingest_paused_at: Some(now()),
        ..resolved(SourceClass::TrustedServer)
    });
    let (body, polls) = scripted(vec![], true);
    let (status, _, _) = call(&h.router, request(SourceClass::TrustedServer, body)).await;
    assert_eq!(status, 429);
    assert_eq!(polls.load(Ordering::SeqCst), 0);
    let report = drain(&h.counters).await;
    assert_eq!(report.hourly, vec![row(Outcome::QuotaExceeded, 1)]);
    assert_eq!(report.last, vec![last(None, Some(Outcome::QuotaExceeded))]);
}

/// A refusal that is not about the token counts as it does for a request
/// without one: a bound token changes neither the answer nor the count.
#[tokio::test]
async fn a_bound_diagnostic_request_refused_for_the_pause_or_the_plan_counts_like_any_other() {
    use super::diagnostic_limits::KNOWN;
    let token = crate::ids::encode_public("prod", "dt", &[9; 16]).unwrap();
    let paused = Resolved {
        ingest_paused_at: Some(now()),
        ..resolved(SourceClass::TrustedServer)
    };
    let mut stopped = resolved(SourceClass::TrustedServer);
    stopped.plan.state = EntitlementState::Inactive;
    for scope in [paused, stopped] {
        let h = counted(scope);
        h.control.set_diagnostic_lookup(KNOWN);
        let mut req = request(SourceClass::TrustedServer, event().to_string());
        req.headers_mut().insert(
            "x-metrilark-diagnostic",
            HeaderValue::from_str(&token).expect("token"),
        );
        assert_eq!(call(&h.router, req).await.0, 429);
        let report = drain(&h.counters).await;
        assert_eq!(report.hourly, vec![row(Outcome::QuotaExceeded, 1)]);
        assert_eq!(report.last, vec![last(None, Some(Outcome::QuotaExceeded))]);
    }
}

/// No token is verified before 3-06: a
/// stranger with the public `pid` must not put a token failure on the project.
#[tokio::test]
async fn a_diagnostic_token_failure_counts_nothing_for_the_project() {
    let h = counted(resolved(SourceClass::PublicBrowser));
    let (body, polls) = scripted(vec![], true);
    let mut req = request(SourceClass::PublicBrowser, body);
    req.headers_mut()
        .insert("x-metrilark-diagnostic", HeaderValue::from_static("any"));
    let (status, _, body) = call(&h.router, req).await;
    assert_eq!(status, 400);
    assert_eq!(body["code"], "diagnostic_token_invalid");
    assert_eq!(polls.load(Ordering::SeqCst), 0);
    let report = drain(&h.counters).await;
    assert!(report.hourly.is_empty(), "{:?}", report.hourly);
    assert!(report.last.is_empty(), "{:?}", report.last);
}

#[tokio::test]
async fn request_refusal_after_the_parse_counts_every_event_of_the_request() {
    let three = || {
        batch(
            ["1", "2", "3"]
                .map(|n| event_with(&format!("019a0015-0000-7000-8000-00000000000{n}")))
                .to_vec(),
        )
    };
    let limited = counted(Resolved {
        admission: Some(RequestAdmission::Refused {
            code: RefusalCode::RateLimited,
            retry_after: 60,
        }),
        ..resolved(SourceClass::TrustedServer)
    });
    assert_eq!(send(&limited.router, three()).await.0, 429);
    assert_eq!(send(&limited.router, event()).await.0, 429);
    let report = drain(&limited.counters).await;
    assert_eq!(report.hourly, vec![row(Outcome::RateLimited, 4)]);
    let short = counted(Resolved {
        admission: Some(RequestAdmission::Admitted { max_events: 2 }),
        ..resolved(SourceClass::TrustedServer)
    });
    assert_eq!(send(&short.router, three()).await.0, 503);
    let report = drain(&short.counters).await;
    assert_eq!(report.hourly, vec![row(Outcome::TemporarilyUnavailable, 3)]);
}

#[tokio::test]
async fn unparsed_body_counts_one_invalid_payload() {
    let h = counted(resolved(SourceClass::TrustedServer));
    let (status, _, _) = call(&h.router, request(SourceClass::TrustedServer, "{")).await;
    assert_eq!(status, 400);
    let report = drain(&h.counters).await;
    assert_eq!(report.hourly, vec![row(Outcome::InvalidPayload, 1)]);
}

#[tokio::test]
async fn refusals_before_or_outside_the_resolved_scope_count_nothing() {
    let h = counted(resolved(SourceClass::TrustedServer));
    let wrong_channel = Request::builder()
        .method("POST")
        .uri(EVENTS_PATH)
        .header("authorization", "Bearer mlk_prod_pk_")
        .body(Body::empty())
        .expect("request");
    assert_eq!(call(&h.router, wrong_channel).await.0, 403);
    let mut media = request(SourceClass::TrustedServer, event().to_string());
    media
        .headers_mut()
        .insert("content-type", HeaderValue::from_static("text/plain"));
    assert_eq!(call(&h.router, media).await.0, 415);
    h.control.set_lookup(Lookup::Unknown);
    assert_eq!(send(&h.router, event()).await.0, 401);
    h.control.set_lookup(Lookup::Resolved(Resolved {
        project_state: ProjectState::Suspended,
        ..resolved(SourceClass::TrustedServer)
    }));
    assert_eq!(send(&h.router, event()).await.0, 410);
    assert_eq!(drain(&h.counters).await, OutcomeReport::default());
}

#[tokio::test(start_paused = true)]
async fn body_timeout_counts_nothing() {
    let h = counted(resolved(SourceClass::TrustedServer));
    let (body, _) = scripted(vec![], true);
    let (status, _, _) = call(&h.router, request(SourceClass::TrustedServer, body)).await;
    assert_eq!(status, 408);
    assert_eq!(drain(&h.counters).await, OutcomeReport::default());
}

#[tokio::test]
async fn without_counters_in_the_config_nothing_is_counted() {
    let recorder = super::recorder::CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let h = Harness::new(SourceClass::TrustedServer);
    let detached = Arc::new(OutcomeCounters::new());
    let mut invalid = event();
    invalid["name"] = json!("bad name");
    assert_eq!(h.send(batch(vec![invalid, event()])).await.0, 202);
    assert_eq!(drain(&detached).await, OutcomeReport::default());
    assert!(!recorder.text().contains("ingest_outcome"));
}

#[tokio::test(start_paused = true)]
async fn failed_token_prefix_and_service_refusals_do_not_count_against_the_project() {
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;
    let h = counted(resolved(SourceClass::PublicBrowser));
    for index in 0..58 {
        let mut req = request(SourceClass::PublicBrowser, Body::empty());
        *req.uri_mut() = format!("{EVENTS_PATH}?dt=invalid").parse().unwrap();
        // First prefix produces a 429; the remaining prefixes exhaust service.
        let prefix = if index < 3 { 0 } else { index - 2 };
        req.extensions_mut().insert(ConnectInfo(
            format!("192.0.{prefix}.1:12")
                .parse::<SocketAddr>()
                .unwrap(),
        ));
        let (status, _, _) = call(&h.router, req).await;
        assert_eq!(
            status,
            if index == 2 {
                429
            } else if index >= 56 {
                503
            } else {
                400
            }
        );
    }
    assert_eq!(drain(&h.counters).await, OutcomeReport::default());
}
