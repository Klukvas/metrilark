//! Real router exercises the ordering and headers, without a journal fixture.
use super::{super::*, support::*};
use crate::{SourceClass, admission::tests::snapshot};
use axum::{body::Body, extract::ConnectInfo, http::Request};
use serde_json::json;
use std::{net::SocketAddr, sync::atomic::Ordering};
fn peer(mut request: Request<Body>, address: &str) -> Request<Body> {
    request
        .extensions_mut()
        .insert(ConnectInfo(address.parse::<SocketAddr>().unwrap()));
    request
}
async fn exhaust_unknown(h: &Harness) {
    h.control.set_lookup(Lookup::Unknown);
    let mut statuses = Vec::new();
    for _ in 0..275 {
        let (status, _, _) = call(
            &h.router,
            peer(request(SourceClass::TrustedServer, "{}"), "192.0.2.1:123"),
        )
        .await;
        statuses.push(status);
    }
    // The first 11 unknown keys (20 * 1.1 / 2) reach the lookup; the gate of
    // the prefix refuses the other 264 before it. Each refusal still debits 0a.
    let mut expected = vec![401; 11];
    expected.extend([429; 264]);
    assert_eq!(statuses, expected);
}
#[tokio::test(start_paused = true)]
async fn erroneous_requests_charge_before_body_and_confirmed_backends_bypass() {
    let h = Harness::new(SourceClass::TrustedServer);
    exhaust_unknown(&h).await;
    let (body, polls) = super::limits::scripted(vec![], true);
    let (status, headers, body) = call(
        &h.router,
        peer(request(SourceClass::TrustedServer, body), "192.0.2.9:123"),
    )
    .await;
    assert_eq!(status, 429);
    assert_eq!(headers["retry-after"], "1");
    assert_eq!(body["scope"], "ip_prefix");
    assert_eq!(polls.load(Ordering::SeqCst), 0);
    h.update(h.resolved.clone());
    assert_eq!(h.send(event()).await.0, 202);
    let mut deleted = h.resolved.clone();
    deleted.project_state = ProjectState::Deleted;
    h.update(deleted);
    // This fake has no cache, so every lookup is a miss: an empty 0a bucket of
    // the prefix refuses it before the lookup (ADR-0004 п. 5); another prefix
    // is untouched. A key the adapter holds is served: see
    // `pg_control::tests::backend_key_limits`.
    assert_eq!(
        call(
            &h.router,
            peer(request(SourceClass::TrustedServer, "{}"), "192.0.2.9:123")
        )
        .await
        .0,
        429
    );
    assert_eq!(
        call(
            &h.router,
            peer(
                request(SourceClass::TrustedServer, "{}"),
                "198.51.100.9:123"
            )
        )
        .await
        .0,
        410
    );
    let bad = Request::builder()
        .method("POST")
        .uri(EVENTS_PATH)
        .body(Body::empty())
        .unwrap();
    assert_eq!(call(&h.router, peer(bad, "192.0.2.9:123")).await.0, 401);
}
#[tokio::test(start_paused = true)]
async fn preflight_never_debits_and_untrusted_forwarded_address_cannot_escape() {
    let h = Harness::new(SourceClass::PublicBrowser);
    for _ in 0..300 {
        let request = Request::builder()
            .method("OPTIONS")
            .uri(EVENTS_PATH)
            .body(Body::empty())
            .unwrap();
        assert_eq!(call(&h.router, peer(request, "192.0.2.1:123")).await.0, 404);
    }
    // A deleted project, not an unknown identifier: unknown ones would spend
    // the failed-search budget of the prefix first (2-37).
    let mut deleted = h.resolved.clone();
    deleted.project_state = ProjectState::Deleted;
    h.update(deleted);
    for _ in 0..275 {
        let mut request = peer(request(SourceClass::PublicBrowser, "{}"), "192.0.2.1:123");
        request
            .headers_mut()
            .insert("x-forwarded-for", "203.0.113.1".parse().unwrap());
        assert_eq!(call(&h.router, request).await.0, 410);
    }
    assert_eq!(
        call(
            &h.router,
            peer(request(SourceClass::PublicBrowser, "{}"), "192.0.2.9:123")
        )
        .await
        .0,
        429
    );
}
#[tokio::test(start_paused = true)]
async fn governor_rejects_all_events_before_validation_with_transient_headers() {
    let h = Harness::new(SourceClass::TrustedServer);
    h.control
        .set_admission_snapshot(Ok(Some(snapshot(2, 0, None))));
    // Invalid events still consume admission; no writer call can mask it.
    let batch = json!({"events":vec![json!({});100]});
    for _ in 0..3 {
        assert_eq!(h.send(batch.clone()).await.0, 202);
    }
    let (status, headers, body) = h.send(batch.clone()).await;
    assert_eq!(status, 503);
    assert_eq!(headers["retry-after"], "5");
    assert_eq!(body["code"], "temporarily_unavailable");
    assert!(body.get("scope").is_none());
    assert_eq!(h.writer.calls(), 0);
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    assert_eq!(h.send(batch).await.0, 202);
}
#[tokio::test(start_paused = true)]
async fn fresh_snapshot_is_used_after_split_and_stale_refuses_without_write() {
    let h = Harness::new(SourceClass::TrustedServer);
    h.control
        .set_admission_snapshot(Ok(Some(snapshot(2, 1000, None))));
    let (status, headers, body) = h.send(event()).await;
    assert_eq!(status, 429);
    assert_eq!(headers["retry-after"], "60");
    assert_eq!(body["scope"], "organization");
    h.control
        .set_admission_snapshot(Err(UnavailableReason::BudgetSnapshotStale));
    assert_eq!(h.send(event()).await.0, 503);
    assert_eq!(h.writer.calls(), 0);
    h.control
        .set_admission_snapshot(Ok(Some(snapshot(2, 0, None))));
    assert_eq!(h.send(event()).await.0, 202);
}
#[tokio::test(start_paused = true)]
async fn expired_owned_snapshot_refuses_before_share_checks_or_debit() {
    for permille in [0, 1000] {
        let h = Harness::new(SourceClass::TrustedServer);
        h.control
            .set_admission_snapshot(Ok(Some(snapshot(2, permille, None))));
        tokio::time::advance(std::time::Duration::from_millis(30_001)).await;
        let (status, headers, body) = h.send(event()).await;
        assert_eq!(status, 503, "share={permille}");
        assert_eq!(headers["retry-after"], "15");
        assert_eq!(body["code"], "temporarily_unavailable");
        assert_eq!(h.writer.calls(), 0);
    }
}
#[tokio::test(start_paused = true)]
async fn environment_prefix_bucket_reports_full_batch_refill_delay() {
    let h = Harness::new(SourceClass::TrustedServer);
    h.control
        .set_admission_snapshot(Ok(Some(snapshot(2, 0, None))));
    let batch = json!({"events":vec![json!({});100]}).to_string();
    for second in 0..=10 {
        if second > 0 {
            tokio::time::advance(std::time::Duration::from_secs(1)).await;
        }
        assert_eq!(
            call(
                &h.router,
                peer(
                    request(SourceClass::TrustedServer, batch.clone()),
                    "192.0.2.1:123"
                )
            )
            .await
            .0,
            202
        );
    }
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    let (status, headers, body) = call(
        &h.router,
        peer(request(SourceClass::TrustedServer, batch), "192.0.2.1:123"),
    )
    .await;
    assert_eq!(status, 429);
    assert_eq!(body["scope"], "ip_prefix");
    assert_eq!(headers["retry-after"], "3");
    assert_eq!(h.writer.calls(), 0);
}
#[tokio::test(start_paused = true)]
async fn staging_environment_bucket_reports_its_own_scope_and_batch_delay() {
    let mut resolved = resolved(SourceClass::TrustedServer);
    resolved.tenant.env_kind = crate::journal::EnvKind::Staging;
    let h = Harness::with(resolved);
    h.control
        .set_admission_snapshot(Ok(Some(snapshot(2, 0, None))));
    let batch = json!({"events":vec![json!({});100]}).to_string();
    let staging_request = || {
        let mut request = request(SourceClass::TrustedServer, batch.clone());
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {}", BACKEND.replacen("mlk_prod_", "mlk_stg_", 1))
                .parse()
                .unwrap(),
        );
        peer(request, "192.0.2.1:123")
    };
    for second in 0..3 {
        if second > 0 {
            tokio::time::advance(std::time::Duration::from_secs(1)).await;
        }
        assert_eq!(call(&h.router, staging_request()).await.0, 202);
    }
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    let (status, headers, body) = call(&h.router, staging_request()).await;
    assert_eq!(status, 429);
    assert_eq!(body["scope"], "environment");
    assert_eq!(headers["retry-after"], "10");
}
#[tokio::test(start_paused = true)]
async fn actual_project_burst_is_exhausted_before_the_global_ceiling() {
    let h = Harness::new(SourceClass::TrustedServer);
    h.control
        .set_admission_snapshot(Ok(Some(snapshot(2, 0, None))));
    let batch = json!({"events":vec![json!({});100]}).to_string();
    let mut sequence = 0;
    for second in 0..=26 {
        if second > 0 {
            tokio::time::advance(std::time::Duration::from_secs(1)).await;
        }
        for third in 0..3 {
            sequence += 1;
            let address = format!("192.10.{sequence}.1:123");
            let (status, headers, body) = call(
                &h.router,
                peer(request(SourceClass::TrustedServer, batch.clone()), &address),
            )
            .await;
            if second == 26 && third == 2 {
                assert_eq!(status, 429);
                assert_eq!(body["scope"], "project");
                assert_eq!(headers["retry-after"], "2");
            } else {
                assert_eq!(status, 202, "second={second} third={third} {body}");
            }
        }
    }
    assert_eq!(h.writer.calls(), 0);
}
#[tokio::test]
async fn fresh_rate_cut_cannot_manufacture_a_missing_legacy_admission_grant() {
    let mut resolved = resolved(SourceClass::TrustedServer);
    resolved.admission = None;
    resolved.context = Arc::new(crate::journal::IngestContext {
        step6: None,
        ..resolved.context.as_ref().clone()
    });
    let h = Harness::with(resolved);
    h.control
        .set_admission_snapshot(Ok(Some(snapshot(2, 0, None))));
    assert_eq!(h.send(event()).await.0, 503);
    assert_eq!(h.writer.calls(), 0);
}
#[tokio::test(start_paused = true)]
async fn local_limits_then_quota_outrank_an_actually_exhausted_global_ceiling() {
    for staging in [false, true] {
        let mut scope = resolved(SourceClass::TrustedServer);
        if staging {
            scope.tenant.env_kind = crate::journal::EnvKind::Staging;
        }
        let h = Harness::with(scope);
        let send = |body: String| {
            let mut request = request(SourceClass::TrustedServer, body);
            if staging {
                request.headers_mut().insert(
                    "authorization",
                    format!("Bearer {}", BACKEND.replacen("mlk_prod_", "mlk_stg_", 1))
                        .parse()
                        .unwrap(),
                );
            }
            request
        };
        for count in [100, 100, 100, 30] {
            let batch = json!({"events":vec![json!({});count]}).to_string();
            assert_eq!(call(&h.router, send(batch)).await.0, 202);
        }
        let mut stopped = h.resolved.clone();
        stopped.plan.state = EntitlementState::Inactive;
        h.update(stopped);
        let (status, headers, body) = call(&h.router, send(event().to_string())).await;
        assert_eq!(status, 429, "{body}");
        if staging {
            assert_eq!(body["code"], "rate_limited");
            assert_eq!(body["scope"], "environment");
            assert_eq!(headers["retry-after"], "1");
        } else {
            assert_eq!(body["code"], "quota_exceeded");
            assert_eq!(body["scope"], "organization");
            assert_eq!(headers["retry-after"], "300");
        }
        assert_eq!(h.writer.calls(), 0);
        assert!(h.writer.journal.snapshot().records.is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn exhausted_prefix_preserves_query_and_wrong_channel_error_priority() {
    let h = Harness::new(SourceClass::TrustedServer);
    exhaust_unknown(&h).await;
    for (query, expected, code) in [
        ("x".repeat(4097), 400, "invalid_payload"),
        (format!("pid={BACKEND}"), 403, "wrong_key_type"),
    ] {
        let request = Request::builder()
            .method("POST")
            .uri(format!("{EVENTS_PATH}?{query}"))
            .body(Body::empty())
            .unwrap();
        let (status, _, body) = call(&h.router, peer(request, "192.0.2.9:123")).await;
        assert_eq!(status, expected, "{body}");
        assert_eq!(body["code"], code);
        if expected == 403 {
            assert!(body["message"].as_str().unwrap().contains("Revoke"));
        }
    }
}
