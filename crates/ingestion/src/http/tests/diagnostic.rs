//! Diagnostic token path: bind before pause/entitlement; live Ok continues.
use super::{
    super::{DiagnosticLookup, DiagnosticTokenStatus, EntitlementState, *},
    diagnostic_limits::{KNOWN, TOKEN_ID},
    limits::scripted,
    support::*,
};
use crate::SourceClass;
use axum::{
    body::Body,
    http::{HeaderMap, Request},
};
use chrono::Duration;
use serde_json::Value;
use std::sync::atomic::Ordering;

/// How the token travels: the header of a server, or `dt` next to `pid` in
/// the query of a browser request.
#[derive(Clone, Copy, Debug)]
enum Transport {
    Header,
    Query,
}

fn with_token(source: SourceClass, transport: Transport, token: &str, body: Body) -> Request<Body> {
    match transport {
        Transport::Header => {
            let mut req = request(source, body);
            req.headers_mut()
                .insert("x-metrilark-diagnostic", token.parse().expect("header"));
            req
        }
        Transport::Query => Request::builder()
            .method("POST")
            .uri(format!("{EVENTS_PATH}?pid={PUBLIC}&dt={token}"))
            .header("content-type", "text/plain;charset=UTF-8")
            .body(body)
            .expect("request"),
    }
}

fn transports(source: SourceClass) -> &'static [Transport] {
    match source {
        // `dt` is public-only; the diagnostic header is backend-only (OpenAPI).
        SourceClass::PublicBrowser => &[Transport::Query],
        _ => &[Transport::Header],
    }
}

fn valid_token() -> String {
    crate::ids::encode_public("prod", "dt", &[9; 16]).expect("dt")
}

async fn diagnostic(
    scope: Resolved,
    transport: Transport,
    lookup: DiagnosticLookup,
    token: &str,
) -> (u16, HeaderMap, Value) {
    let source = scope.tenant.source_class;
    let h = Harness::with(scope);
    h.control.set_diagnostic_lookup(lookup);
    let (body, polls) = scripted(vec![], true);
    let answer = call(&h.router, with_token(source, transport, token, body)).await;
    assert_eq!(polls.load(Ordering::SeqCst), 0, "no byte of the body");
    assert_eq!(h.writer.calls(), 0);
    answer
}

fn inactive(scope: &mut Resolved) {
    scope.plan.state = EntitlementState::Inactive;
}
fn on_hold(scope: &mut Resolved) {
    scope.plan.state = EntitlementState::Hold;
}
fn expired_trial(scope: &mut Resolved) {
    scope.plan.state = EntitlementState::Trial {
        trial_eligible: true,
    };
    scope.plan.ingest_stops_at = Some(now() - Duration::days(1));
}
fn used_trial(scope: &mut Resolved) {
    scope.plan.state = EntitlementState::Trial {
        trial_eligible: false,
    };
}
fn never_allowed(scope: &mut Resolved) {
    scope.plan.ingest_allowed_from = None;
}
fn closed_without_a_version(scope: &mut Resolved) {
    scope.plan.state = EntitlementState::VersionMissing;
    scope.plan.ingest_stops_at = Some(now() - Duration::days(1));
}
const STOPS: [fn(&mut Resolved); 6] = [
    inactive,
    on_hold,
    expired_trial,
    used_trial,
    never_allowed,
    closed_without_a_version,
];

/// After a successful bind, pause and stopped plan stay indistinguishable.
#[tokio::test]
async fn without_the_right_to_ingest_a_bound_token_gets_the_answer_of_the_pause() {
    let token = valid_token();
    for source in [SourceClass::TrustedServer, SourceClass::PublicBrowser] {
        for &transport in transports(source) {
            let paused = Resolved {
                ingest_paused_at: Some(now()),
                ..resolved(source)
            };
            let paused = diagnostic(paused, transport, KNOWN, &token).await;
            assert_eq!(paused.0, 429, "{source:?} {transport:?}");
            for stop in STOPS {
                let mut scope = resolved(source);
                stop(&mut scope);
                let (status, headers, body) = diagnostic(scope, transport, KNOWN, &token).await;
                assert_eq!(status, 429, "{source:?} {transport:?}");
                assert_eq!(body["code"], "quota_exceeded", "{source:?}");
                assert_eq!(headers["retry-after"], "300", "{source:?}");
                assert_eq!(
                    (status, headers, body),
                    paused,
                    "diagnostic stop and pause must be indistinguishable"
                );
            }
        }
    }
}

/// An invalid token is refused before pause/entitlement (OpenAPI order).
#[tokio::test]
async fn an_invalid_token_is_refused_before_pause_or_entitlement() {
    let paused = Resolved {
        ingest_paused_at: Some(now()),
        ..resolved(SourceClass::TrustedServer)
    };
    let (status, _, body) = diagnostic(paused, Transport::Header, KNOWN, "any").await;
    assert_eq!(status, 400);
    assert_eq!(body["code"], "diagnostic_token_invalid");
}

#[tokio::test]
async fn a_contradictory_plan_snapshot_is_503_for_a_bound_token() {
    let mut scope = resolved(SourceClass::TrustedServer);
    scope.plan.state = EntitlementState::PastDue;
    scope.plan.ingest_stops_at = None;
    let (status, headers, body) = diagnostic(scope, Transport::Header, KNOWN, &valid_token()).await;
    assert_eq!(status, 503);
    assert_eq!(body["code"], "temporarily_unavailable");
    assert_eq!(headers["retry-after"], "15");
}

#[tokio::test]
async fn with_the_right_to_ingest_an_unknown_token_answers_invalid() {
    for source in [SourceClass::TrustedServer, SourceClass::PublicBrowser] {
        for &transport in transports(source) {
            let (status, headers, body) = diagnostic(
                resolved(source),
                transport,
                DiagnosticLookup::Unknown,
                &valid_token(),
            )
            .await;
            assert_eq!(status, 400, "{source:?} {transport:?}");
            assert_eq!(body["code"], "diagnostic_token_invalid", "{source:?}");
            assert!(!headers.contains_key("retry-after"), "{source:?}");
        }
    }
}

#[tokio::test]
async fn expired_replaced_and_exhausted_tokens_write_outcome_and_refuse() {
    let token = valid_token();
    let h = Harness::new(SourceClass::TrustedServer);
    for (status, expected) in [
        (DiagnosticTokenStatus::Expired, "diagnostic_token_expired"),
        (DiagnosticTokenStatus::Replaced, "diagnostic_token_replaced"),
        (
            DiagnosticTokenStatus::Exhausted,
            "diagnostic_token_exhausted",
        ),
    ] {
        h.control.set_diagnostic_lookup(DiagnosticLookup::Found {
            token_id: TOKEN_ID,
            status,
        });
        let (body, polls) = scripted(vec![], true);
        let (code, _, response) = call(
            &h.router,
            with_token(SourceClass::TrustedServer, Transport::Header, &token, body),
        )
        .await;
        assert_eq!(code, 400, "{status:?}");
        assert_eq!(response["code"], "diagnostic_token_invalid", "{status:?}");
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        let outcomes = h.control.diagnostic_outcomes();
        let last = outcomes.last().expect("outcome");
        assert_eq!(last.0, TOKEN_ID);
        assert_eq!(last.2.as_str(), expected, "{status:?}");
    }
}

#[tokio::test]
async fn a_bound_token_accepts_one_event_as_diagnostic() {
    let token = valid_token();
    let h = Harness::new(SourceClass::TrustedServer);
    h.control.set_diagnostic_lookup(KNOWN);
    let (status, _, body) = call(
        &h.router,
        with_token(
            SourceClass::TrustedServer,
            Transport::Header,
            &token,
            event().to_string().into(),
        ),
    )
    .await;
    assert_eq!(status, 202, "{body}");
    assert_eq!(h.writer.calls(), 1);
    assert_eq!(h.control.diagnostic_reserves(), 1);
    let record = &h.writer.journal.snapshot().records[0];
    assert_eq!(record.bill_class, crate::record::BillClass::Diagnostic);
    let outcomes = h.control.diagnostic_outcomes();
    assert_eq!(outcomes.last().map(|o| o.2.as_str()), Some("accepted"));
    assert_eq!(outcomes.last().map(|o| o.0), Some(TOKEN_ID));
}

/// ADR-0011: a signal and a token event share a class, so the worker tells
/// them apart by the pair; a token event must never carry it.
#[tokio::test]
async fn a_token_does_not_carry_an_engagement_signal_and_is_not_spent() {
    let h = Harness::new(SourceClass::PublicBrowser);
    h.control.set_diagnostic_lookup(KNOWN);
    let signal = serde_json::json!({
        "schema_version": 1,
        "event_id": "019a0015-0000-7000-8000-000000000003",
        "name": "engagement",
        "occurred_at": now().to_rfc3339(),
        "pageview_id": "019a0015-0000-7000-8000-000000000004",
        "engaged_ms": 1000,
    });
    let (status, _, body) = call(
        &h.router,
        with_token(
            SourceClass::PublicBrowser,
            Transport::Query,
            &valid_token(),
            signal.to_string().into(),
        ),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], "invalid_payload");
    assert_eq!(h.control.diagnostic_reserves(), 0);
    assert!(h.writer.journal.snapshot().records.is_empty());
}

#[tokio::test]
async fn the_eleventh_distinct_event_is_refused_when_reserve_is_exhausted() {
    let token = valid_token();
    let h = Harness::new(SourceClass::TrustedServer);
    h.control.set_diagnostic_lookup(KNOWN);
    h.control
        .set_diagnostic_reserve(crate::http::DiagnosticReserve::Exhausted);
    let (status, _, body) = call(
        &h.router,
        with_token(
            SourceClass::TrustedServer,
            Transport::Header,
            &token,
            event().to_string().into(),
        ),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], "diagnostic_token_invalid");
    assert_eq!(h.writer.calls(), 0);
    assert_eq!(h.control.diagnostic_reserves(), 1);
    assert_eq!(
        h.control.diagnostic_outcomes().last().map(|o| o.2.as_str()),
        Some("diagnostic_token_exhausted")
    );
}

#[tokio::test]
async fn a_diagnostic_batch_is_refused_without_writing() {
    let token = valid_token();
    let h = Harness::new(SourceClass::TrustedServer);
    h.control.set_diagnostic_lookup(KNOWN);
    let first = event();
    let mut second = event();
    second["event_id"] = Value::String("019a0015-0000-7000-8000-000000000002".into());
    let batch = serde_json::json!({"events": [first, second]});
    let (status, _, body) = call(
        &h.router,
        with_token(
            SourceClass::TrustedServer,
            Transport::Header,
            &token,
            batch.to_string().into(),
        ),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], "diagnostic_token_invalid");
    assert_eq!(h.writer.calls(), 0);
    assert_eq!(h.control.diagnostic_reserves(), 0);
}

#[tokio::test]
async fn control_plane_unavailable_on_lookup_is_503_only_for_diagnostics() {
    let token = valid_token();
    let h = Harness::new(SourceClass::TrustedServer);
    h.control
        .set_diagnostic_lookup(DiagnosticLookup::Unavailable);
    let (status, headers, body) = call(
        &h.router,
        with_token(
            SourceClass::TrustedServer,
            Transport::Header,
            &token,
            event().to_string().into(),
        ),
    )
    .await;
    assert_eq!(status, 503);
    assert_eq!(body["code"], "temporarily_unavailable");
    assert!(headers.contains_key("retry-after"));
    assert_eq!(h.writer.calls(), 0);
}
