//! Public identifier and diagnostic token failure budgets never share a
//! bucket (ADR-0004 п. 5, 2-37). This control plane has no caches: through
//! the default gated lookup every lookup counts as a primary search.
use super::{
    super::{DiagnosticLookup, Lookup},
    diagnostic_limits::token_request,
    recorder::CounterLog,
    support::*,
};
use crate::SourceClass;
use axum::{body::Body, extract::ConnectInfo};
use std::net::SocketAddr;

/// No sampler cut: the unknown-live scale 0.55 of every nominal value.
const PID_PREFIX_BURST: usize = 11;
/// 50 × 0.55 = 27.5: the fractional unit admits no 28th failure.
const PID_SERVICE_BURST: usize = 27;
const TOKEN_SERVICE_BURST: usize = 55;

async fn pid_status(h: &Harness, address: &str) -> u16 {
    let mut req = request(SourceClass::PublicBrowser, event().to_string());
    req.extensions_mut()
        .insert(ConnectInfo(address.parse::<SocketAddr>().unwrap()));
    call(&h.router, req).await.0
}
async fn token_status(h: &Harness, address: &str) -> u16 {
    call(&h.router, token_request("invalid", address, Body::empty()))
        .await
        .0
}
/// Requests answered `expected` from `address(index)` before another status.
async fn run(
    h: &Harness,
    expected: u16,
    address: impl Fn(usize) -> String,
    token: bool,
) -> (usize, u16) {
    for index in 0..1000 {
        let status = if token {
            token_status(h, &address(index)).await
        } else {
            pid_status(h, &address(index)).await
        };
        if status != expected {
            return (index, status);
        }
    }
    panic!("the budget never ran out");
}
fn spread(index: usize) -> String {
    format!("10.{}.{}.1:12", index / 256, index % 256)
}

#[tokio::test(start_paused = true)]
async fn an_identifier_enumeration_leaves_the_token_budgets_intact() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let h = Harness::new(SourceClass::TrustedServer);
    h.control.set_diagnostic_lookup(DiagnosticLookup::Unknown);
    h.control.set_lookup(Lookup::Unknown);
    let same = |_| "192.0.2.1:12".to_owned();
    assert_eq!(run(&h, 401, same, false).await, (PID_PREFIX_BURST, 429));
    let rest = run(&h, 401, |index| spread(index + 1), false).await;
    assert_eq!(rest, (PID_SERVICE_BURST - PID_PREFIX_BURST, 503));
    let lookups = h.control.lookups();

    h.update(h.resolved.clone());
    // The token budgets of the same prefix and of the service are untouched.
    assert_eq!(token_status(&h, "192.0.2.1:12").await, 400);
    assert_eq!(token_status(&h, "192.0.2.1:12").await, 400);
    assert_eq!(token_status(&h, "192.0.2.1:12").await, 429);
    assert_eq!(token_status(&h, "198.51.100.1:12").await, 400);
    assert_eq!(
        h.control.lookups(),
        lookups + 4,
        "backend keys pass no gate"
    );
    let refusals = |kind, scope| {
        recorder.total(
            "ingest_failed_lookup_refusals_total",
            &[("kind", kind), ("scope", scope)],
        )
    };
    assert_eq!(refusals("public_id", "ip_prefix"), 1);
    assert_eq!(refusals("public_id", "service"), 1);
    assert_eq!(refusals("diagnostic_token", "ip_prefix"), 1);
    assert_eq!(refusals("diagnostic_token", "service"), 0);
}

#[tokio::test(start_paused = true)]
async fn a_token_enumeration_leaves_the_identifier_budgets_intact() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let h = Harness::new(SourceClass::TrustedServer);
    h.control.set_diagnostic_lookup(DiagnosticLookup::Unknown);
    assert_eq!(run(&h, 400, spread, true).await, (TOKEN_SERVICE_BURST, 503));
    h.control.set_lookup(Lookup::Unknown);
    let same = |_| "10.0.0.1:12".to_owned();
    assert_eq!(run(&h, 401, same, false).await, (PID_PREFIX_BURST, 429));
    let refusals = |kind, scope| {
        recorder.total(
            "ingest_failed_lookup_refusals_total",
            &[("kind", kind), ("scope", scope)],
        )
    };
    assert_eq!(refusals("diagnostic_token", "service"), 1);
    assert_eq!(refusals("public_id", "ip_prefix"), 1);
}
