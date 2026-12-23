//! `ControlPlane::key_used`: only for a backend key that passed the whole
//! authorization, with the browser signal from `Origin`/`Sec-Fetch-Site`;
//! and the plan gate for a trial without its plan version.
use super::{super::*, recorder::CounterLog, support::*};
use crate::SourceClass;
use axum::http::HeaderValue;
use uuid::Uuid;

const KEY: Uuid = Uuid::from_u128(4);

async fn send_with(h: &Harness, headers: &[(&'static str, &'static str)]) -> u16 {
    let mut req = request(h.resolved.tenant.source_class, event().to_string());
    for (name, value) in headers {
        req.headers_mut()
            .insert(*name, HeaderValue::from_static(value));
    }
    call(&h.router, req).await.0
}

#[tokio::test]
async fn an_authorized_backend_request_reports_its_key_and_browser_signal() {
    let log = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    let h = Harness::new(SourceClass::TrustedServer);
    assert_eq!(send_with(&h, &[]).await, 202);
    assert_eq!(
        send_with(&h, &[("origin", "https://shop.example")]).await,
        202
    );
    assert_eq!(
        send_with(&h, &[("sec-fetch-site", "cross-site")]).await,
        202
    );
    assert_eq!(
        h.control.key_uses(),
        vec![(KEY, false), (KEY, true), (KEY, true)]
    );
    assert_eq!(
        log.total(BROWSER_USE_TOTAL, &[]),
        2,
        "only the browser uses"
    );
}

#[tokio::test]
async fn public_unknown_and_unavailable_scopes_report_no_key_use() {
    let log = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    let public = Harness::new(SourceClass::PublicBrowser);
    assert_eq!(
        send_with(&public, &[("origin", "https://a.example")]).await,
        202
    );
    assert!(public.control.key_uses().is_empty());

    let h = Harness::new(SourceClass::TrustedServer);
    h.control.set_lookup(Lookup::Unknown);
    assert_eq!(send_with(&h, &[]).await, 401);
    let mut deleting = resolved(SourceClass::TrustedServer);
    deleting.project_state = ProjectState::Suspended;
    h.update(deleting);
    assert_eq!(send_with(&h, &[]).await, 410);
    let mut paused = resolved(SourceClass::TrustedServer);
    paused.ingest_paused_at = Some(now());
    h.update(paused);
    assert_eq!(send_with(&h, &[]).await, 429);
    // A record past its TTL is never used, so there is no use to report.
    let stale = Resolved {
        fetched_at_utc: now() - chrono::Duration::seconds(61),
        ..resolved(SourceClass::TrustedServer)
    };
    h.update(stale);
    assert_eq!(send_with(&h, &[]).await, 503);
    assert!(h.control.key_uses().is_empty());
    let browser = [("origin", "https://a.example")];
    h.update(Resolved {
        project_state: ProjectState::Suspended,
        ..resolved(SourceClass::TrustedServer)
    });
    assert_eq!(send_with(&h, &browser).await, 410);
    assert_eq!(
        log.total(BROWSER_USE_TOTAL, &[]),
        0,
        "authorized requests only"
    );
}

#[tokio::test]
async fn a_trial_without_a_plan_version_is_503_while_open_and_429_once_closed() {
    let mut scope = resolved(SourceClass::PublicBrowser);
    scope.plan.state = EntitlementState::VersionMissing;
    scope.plan.ingest_stops_at = Some(now() + chrono::Duration::days(29));
    let h = Harness::with(scope);
    let (status, headers, body) = h.send(event()).await;
    assert_eq!(status, 503);
    assert_eq!(body["code"], "temporarily_unavailable");
    assert_eq!(
        headers["retry-after"], "15",
        "cp_snapshot_inconsistent class"
    );
    assert_eq!(h.writer.calls(), 0);
    // The same snapshot once the trial window has closed: a quota stop.
    let mut scope = resolved(SourceClass::PublicBrowser);
    scope.plan.state = EntitlementState::VersionMissing;
    scope.plan.ingest_allowed_from = Some(now() - chrono::Duration::days(31));
    scope.plan.ingest_stops_at = Some(now() - chrono::Duration::days(1));
    let h = Harness::with(scope);
    let (status, headers, body) = h.send(event()).await;
    assert_eq!(status, 429);
    assert_eq!(body["code"], "quota_exceeded");
    assert_eq!(headers["retry-after"], "300");
    assert_eq!(h.writer.calls(), 0);
    // No trial and no plan: the bounds are empty, a quota stop as before.
    let mut scope = resolved(SourceClass::PublicBrowser);
    scope.plan.state = EntitlementState::Inactive;
    scope.plan.ingest_allowed_from = None;
    let h = Harness::with(scope);
    assert_eq!(h.send(event()).await.0, 429);
}
