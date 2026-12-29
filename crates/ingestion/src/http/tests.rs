mod admission;
mod backend_key_gate;
mod body_budget;
mod counters;
mod diagnostic;
mod diagnostic_concurrency;
mod diagnostic_limits;
mod freshness;
mod golden;
mod keepalive;
mod key_use;
pub(crate) mod labels;
mod limits;
mod outcome;
mod overload;
mod paired_cut;
mod pause;
mod privacy;
mod public_id_limits;
mod query;
mod rate_limits;
mod reasons;
pub(crate) mod recorder;
mod request_id;
mod retry;
mod runtime;
mod shedding;
mod stale;
pub(crate) mod support;
mod transport;
use super::*;
use crate::journal::*;
use crate::{SourceClass, journal::fake::Fault};
use axum::{
    body::Body,
    http::{HeaderValue, Request},
};
use chrono::Duration;
use serde_json::json;
use support::*;

#[tokio::test]
async fn credentials_channel_precedes_crc_ambiguity_and_malformed_headers() {
    let h = Harness::new(SourceClass::TrustedServer);
    for (name, value, uri) in [
        ("x-metrilark-project", "mlk_prod_sk_", "/v1/events"),
        ("authorization", "Bearer mlk_stg_pk_badcrc", "/v1/events"),
        ("x-metrilark-project", PUBLIC, "/v1/events?pid=mlk_stg_sk_"),
    ] {
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header(name, value)
            .body(Body::empty())
            .expect("request");
        let (status, _, body) = call(&h.router, request).await;
        assert_eq!(status, 403);
        assert_eq!(body["code"], "wrong_key_type");
    }
    let mut req = request(SourceClass::PublicBrowser, Body::empty());
    req.headers_mut().insert(
        "x-metrilark-project",
        HeaderValue::from_static("mlk_prod_sk_"),
    );
    req.headers_mut().insert(
        "authorization",
        HeaderValue::from_bytes(&[0xff]).expect("obs-text"),
    );
    assert_eq!(call(&h.router, req).await.0, 403);
    assert_eq!(h.control.lookups(), 0);
    assert_eq!(h.writer.calls(), 0);
}
#[tokio::test]
async fn bad_unknown_and_repeated_header_credentials_are_401_before_body() {
    let h = Harness::new(SourceClass::PublicBrowser);
    for raw in [
        "bad",
        "mlk_prod_pk_00000000000000000000000000tsp03g0",
        "mlK_prod_pk_00000000000000000000000000tsp03gg",
    ] {
        let uri = format!(
            "/v1/events?pid={}",
            url::form_urlencoded::byte_serialize(raw.as_bytes()).collect::<String>()
        );
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "text/plain")
            .body(Body::empty())
            .expect("request");
        assert_eq!(call(&h.router, req).await.0, 401);
    }
    let mut req = request(SourceClass::PublicBrowser, Body::empty());
    req.headers_mut()
        .append("x-metrilark-project", HeaderValue::from_static(PUBLIC));
    assert_eq!(call(&h.router, req).await.0, 401);
    assert_eq!(h.control.lookups(), 0);
    h.control.set_lookup(Lookup::Unknown);
    assert_eq!(h.send(event()).await.0, 401);
    h.control.set_lookup(Lookup::Unavailable);
    let (status, headers, _) = h.send(event()).await;
    assert_eq!(status, 503);
    assert_eq!(headers["retry-after"], "5");
    assert_eq!(h.writer.calls(), 0);
}
/// ADR-0013: a read token is well-formed for the control API only.
#[tokio::test]
async fn a_read_token_is_401_on_every_channel_without_a_lookup() {
    const READ: &str = "mlk_rt_00000000000000000000000000000000000000000002CZclj";
    for source in [SourceClass::PublicBrowser, SourceClass::TrustedServer] {
        let h = Harness::new(source);
        for (name, value, uri) in [
            (
                "authorization",
                format!("Bearer {READ}"),
                "/v1/events".to_owned(),
            ),
            (
                "x-metrilark-project",
                READ.to_owned(),
                "/v1/events".to_owned(),
            ),
            ("x-unused", String::new(), format!("/v1/events?pid={READ}")),
        ] {
            // `pid` in the query belongs to the simple text/plain request.
            let content_type = if uri.contains("pid=") {
                "text/plain"
            } else {
                "application/json"
            };
            let request = Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", content_type)
                .header(name, value)
                .body(Body::empty())
                .expect("request");
            assert_eq!(call(&h.router, request).await.0, 401, "{name}");
        }
        assert_eq!(h.control.lookups(), 0);
        assert_eq!(h.writer.calls(), 0);
    }
}
#[tokio::test]
async fn auth_vectors_and_ascii_case_use_shared_crc_codecs() {
    let vectors: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../docs/contracts/fixtures/vectors/ids.json"
    ))
    .expect("vectors");
    public_vectors(&vectors).await;
    backend_vectors(&vectors).await;
}
async fn public_vectors(vectors: &serde_json::Value) {
    for vector in vectors["public_ids"]
        .as_array()
        .expect("ids")
        .iter()
        .filter(|v| v["kind"] == "pk")
    {
        let h = Harness::new(SourceClass::PublicBrowser);
        let mut scope = h.resolved.clone();
        if vector["normalized"]
            .as_str()
            .is_some_and(|v| v.starts_with("mlk_stg_"))
        {
            scope.tenant.env_kind = EnvKind::Staging;
        }
        h.update(scope);
        let value = vector["input"].as_str().expect("id");
        let uri = format!(
            "/v1/events?pid={}",
            url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
        );
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "text/plain")
            .body(Body::from(event().to_string()))
            .expect("request");
        assert_eq!(
            call(&h.router, req).await.0,
            if vector["valid"] == true { 202 } else { 401 },
            "{}",
            vector["id"]
        );
    }
}
async fn backend_vectors(vectors: &serde_json::Value) {
    for vector in vectors["secret_keys"].as_array().expect("keys") {
        let h = Harness::new(SourceClass::TrustedServer);
        let mut scope = h.resolved.clone();
        if vector["environment"] == "stg" {
            scope.tenant.env_kind = EnvKind::Staging;
        }
        h.update(scope);
        let mut req = request(SourceClass::TrustedServer, event().to_string());
        req.headers_mut().insert(
            "authorization",
            format!("Bearer {}", vector["input"].as_str().expect("key"))
                .parse()
                .expect("header"),
        );
        assert_eq!(
            call(&h.router, req).await.0,
            if vector["valid"] == true { 202 } else { 401 }
        );
    }
}
#[tokio::test]
async fn unavailable_projects_and_environment_mismatch_never_write() {
    for state in [
        ProjectState::Suspended,
        ProjectState::Deleted,
        ProjectState::Hold,
    ] {
        let mut scope = resolved(SourceClass::TrustedServer);
        scope.project_state = state;
        let h = Harness::with(scope);
        assert_eq!(h.send(event()).await.0, 410);
        assert_eq!(h.writer.calls(), 0);
    }
    let mut scope = resolved(SourceClass::TrustedServer);
    scope.organization_hold = true;
    let h = Harness::with(scope);
    assert_eq!(h.send(event()).await.0, 410);
    let mut scope = resolved(SourceClass::TrustedServer);
    scope.tenant.env_kind = EnvKind::Staging;
    let h = Harness::with(scope);
    assert_eq!(h.send(event()).await.0, 401);
    assert_eq!(h.writer.calls(), 0);
}
#[tokio::test]
async fn plan_boundaries_use_ingestion_clock_and_fail_before_journal() {
    for state in [
        EntitlementState::Paid,
        EntitlementState::Trial {
            trial_eligible: true,
        },
        EntitlementState::PastDue,
    ] {
        for offset in [-1, 0, 1] {
            let mut scope = resolved(SourceClass::TrustedServer);
            scope.fetched_at_utc = now() - Duration::seconds(1);
            scope.plan.state = state;
            scope.plan.ingest_stops_at = Some(now());
            let h = Harness::with(scope);
            h.control.set_now(now() + Duration::milliseconds(offset));
            h.writer
                .journal
                .clocks
                .set_utc(now() + Duration::seconds(1));
            assert_eq!(h.send(event()).await.0, if offset < 0 { 202 } else { 429 });
            assert_eq!(h.writer.calls(), usize::from(offset < 0));
        }
    }
    for state in [
        EntitlementState::Inactive,
        EntitlementState::Hold,
        EntitlementState::Trial {
            trial_eligible: false,
        },
    ] {
        let mut scope = resolved(SourceClass::PublicBrowser);
        scope.plan.state = state;
        let h = Harness::with(scope);
        let (status, headers, body) = h.send(event()).await;
        assert_eq!(status, 429);
        assert_eq!(headers["retry-after"], "300");
        assert_eq!(body["code"], "quota_exceeded");
        assert_eq!(h.writer.calls(), 0);
    }
}
#[tokio::test]
async fn no_missing_entitlement_or_admission_can_grant_ingestion() {
    let mut scope = resolved(SourceClass::PublicBrowser);
    scope.plan.ingest_allowed_from = None;
    let h = Harness::with(scope);
    assert_eq!(h.send(event()).await.0, 429);
    for admission in [
        None,
        Some(RequestAdmission::Unavailable),
        Some(RequestAdmission::Admitted { max_events: 0 }),
    ] {
        let mut scope = resolved(SourceClass::PublicBrowser);
        scope.admission = admission;
        let h = Harness::with(scope);
        assert_eq!(h.send(event()).await.0, 503);
        assert_eq!(h.writer.calls(), 0);
    }
    let mut scope = resolved(SourceClass::PublicBrowser);
    scope.admission = Some(RequestAdmission::Refused {
        code: RefusalCode::RateLimited,
        retry_after: 60,
    });
    let h = Harness::with(scope);
    let (status, headers, _) = h.send(event()).await;
    assert_eq!(status, 429);
    assert_eq!(headers["retry-after"], "60");
    assert_eq!(h.writer.calls(), 0);
}
#[tokio::test]
async fn batches_keep_indices_and_single_outcomes_match_http_contract() {
    let h = Harness::new(SourceClass::TrustedServer);
    let mut invalid = event();
    invalid["name"] = json!("bad name");
    let mut conflict = event();
    conflict["name"] = json!("other");
    let body = json!({"batch_id":"b1","events":[invalid,event(),event(),conflict]});
    let (status, _, body) = h.send(body).await;
    assert_eq!(status, 202);
    assert_eq!(body["batch_id"], "b1");
    let statuses: Vec<_> = body["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|v| v["status"].as_str().expect("status"))
        .collect();
    assert_eq!(
        statuses,
        vec!["rejected", "accepted", "duplicate", "conflict"]
    );
    for (index, result) in body["results"]
        .as_array()
        .expect("results")
        .iter()
        .enumerate()
    {
        assert_eq!(result["index"], index);
    }
    let indices: Vec<_> = h.writer.inputs.lock().expect("inputs")[0]
        .candidates
        .iter()
        .map(|c| c.index)
        .collect();
    assert_eq!(indices, vec![1, 2, 3]);
    let mut conflict = event();
    conflict["name"] = json!("changed");
    let (status, _, body) = h.send(conflict).await;
    assert_eq!(status, 409);
    assert_eq!(body["code"], "event_conflict");
    assert!(body.get("results").is_none());
    assert_eq!(h.writer.journal.snapshot().records.len(), 1);
}
#[tokio::test]
async fn public_duplicate_has_only_three_fields_and_trusted_business_original_only() {
    let browser = Harness::new(SourceClass::PublicBrowser);
    assert_eq!(browser.send(event()).await.0, 202);
    let (_, _, duplicate) = browser.send(event()).await;
    assert_eq!(
        duplicate,
        json!({"results":[{"index":0,"event_id":ID,"status":"duplicate"}]})
    );
    let h = Harness::new(SourceClass::TrustedServer);
    let mut first = event();
    first["business_key"] = json!("order-private-marker");
    assert_eq!(h.send(first.clone()).await.0, 202);
    let (_, _, same) = h.send(first.clone()).await;
    assert!(same["results"][0].get("original_event_id").is_none());
    first["event_id"] = json!("019a0015-0000-7000-8000-000000000002");
    let (_, _, other) = h.send(first).await;
    assert_eq!(other["results"][0]["original_event_id"], ID);
    assert_eq!(other["results"][0]["code"], "business_key_duplicate");
}
#[tokio::test]
async fn unknown_commit_returns503_retry5_then_duplicate() {
    let h = Harness::new(SourceClass::TrustedServer);
    h.writer.journal.fault_next(Fault {
        unknown_commit: Some(true),
        ..Fault::default()
    });
    let (status, headers, body) = h.send(event()).await;
    assert_eq!(status, 503);
    // Storage-class cause (unknown COMMIT outcome): 5 s, fixed test jitter.
    assert_eq!(headers["retry-after"], "5");
    assert_eq!(body["code"], "temporarily_unavailable");
    let (status, _, body) = h.send(event()).await;
    assert_eq!(status, 202);
    assert_eq!(body["results"][0]["status"], "duplicate");
    assert_eq!(h.writer.journal.snapshot().records.len(), 1);
}
#[tokio::test]
async fn diagnostic_never_falls_through_and_other_routes_are_json404() {
    let h = Harness::new(SourceClass::TrustedServer);
    let mut req = request(SourceClass::TrustedServer, event().to_string());
    req.headers_mut().insert(
        "x-metrilark-diagnostic",
        HeaderValue::from_static("mlk_prod_dt_bad"),
    );
    assert_eq!(call(&h.router, req).await.0, 400);
    for (method, uri) in [
        ("GET", EVENTS_PATH),
        ("OPTIONS", EVENTS_PATH),
        ("POST", "/other"),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .expect("request");
        let (status, _, body) = call(&h.router, req).await;
        assert_eq!(status, 404);
        assert_eq!(body["code"], "not_found");
    }
    assert_eq!(h.writer.calls(), 0);
}

#[tokio::test]
async fn writer_rejects_duplicate_descending_and_out_of_range_original_indices() {
    let h = Harness::new(SourceClass::TrustedServer);
    assert_eq!(h.send(event()).await.0, 202);
    let input = h.writer.inputs.lock().expect("input")[0].clone();
    for indices in [vec![0, 0], vec![2, 1], vec![100]] {
        let candidates = indices
            .into_iter()
            .map(|index| Candidate {
                index,
                ..input.candidates[0].clone()
            })
            .collect();
        let invalid = WriteInput {
            candidates,
            ..input.clone()
        };
        assert!(matches!(
            h.writer.journal.write(invalid).await,
            Err(WriteError::Unavailable {
                reason: UnavailableReason::InvalidWriteInput,
                ..
            })
        ));
    }
    let sparse = WriteInput {
        candidates: vec![Candidate {
            index: 99,
            ..input.candidates[0].clone()
        }],
        ..input
    };
    assert_eq!(
        h.writer.journal.write(sparse).await.expect("sparse").events[0].index,
        99
    );
}
#[tokio::test]
async fn accepted_at_keeps_primary_microseconds_and_tariff_at_acceptance() {
    let mut scope = resolved(SourceClass::TrustedServer);
    scope.context = std::sync::Arc::new(IngestContext {
        tariff_versions: vec![
            TariffVersion {
                effective_from: now() - Duration::hours(1),
                version: 3,
            },
            TariffVersion {
                effective_from: now(),
                version: 4,
            },
        ],
        ..(*scope.context).clone()
    });
    let h = Harness::with(scope);
    h.writer
        .journal
        .clocks
        .set_utc(now() + Duration::microseconds(123456));
    let (status, _, body) = h.send(event()).await;
    assert_eq!(status, 202);
    assert_eq!(
        body["results"][0]["accepted_at"],
        "2026-11-11T10:00:00.123456Z"
    );
    assert_eq!(
        h.writer.journal.snapshot().records[0].tariff_rules_version,
        4
    );
}

#[tokio::test]
async fn journal_refusals_have_closed_status_and_retry_mapping() {
    for (code, retry, status, expected_retry) in [
        (RefusalCode::QuotaExceeded, 1, 429, Some("300")),
        (RefusalCode::RateLimited, 0, 429, Some("1")),
        (RefusalCode::RateLimited, 120, 429, Some("60")),
        (RefusalCode::ProjectUnavailable, 1, 410, None),
    ] {
        let mut scope = resolved(SourceClass::TrustedServer);
        scope.context = std::sync::Arc::new(IngestContext {
            step6: Some(Step6Witness::Refused {
                code,
                retry_after: retry,
            }),
            ..(*scope.context).clone()
        });
        let h = Harness::with(scope);
        let (actual, headers, _) = h.send(event()).await;
        assert_eq!(actual, status);
        assert_eq!(
            headers
                .get("retry-after")
                .map(|v| v.to_str().expect("header")),
            expected_retry
        );
        assert!(h.writer.journal.snapshot().records.is_empty());
    }
}
#[tokio::test]
async fn browser_stop_refuses_duplicate_before_journal() {
    let h = Harness::new(SourceClass::PublicBrowser);
    assert_eq!(h.send(event()).await.0, 202);
    let mut scope = h.resolved.clone();
    scope.plan.ingest_stops_at = Some(now());
    h.update(scope);
    let (status, headers, body) = h.send(event()).await;
    assert_eq!(status, 429);
    assert_eq!(headers["retry-after"], "300");
    assert_eq!(body["code"], "quota_exceeded");
    assert_eq!(h.writer.calls(), 1);
}
#[tokio::test]
async fn entitlement_gate_is_independent_of_both_primary_clock_skews() {
    for skew in [-1, 1] {
        let mut scope = resolved(SourceClass::TrustedServer);
        scope.plan.ingest_stops_at = Some(now() + Duration::milliseconds(1));
        let h = Harness::with(scope);
        let primary = now() + Duration::seconds(skew);
        h.writer.journal.clocks.set_utc(primary);
        let mut payload = event();
        payload["occurred_at"] = json!(primary);
        assert_eq!(h.send(payload).await.0, 202);
        assert_eq!(h.writer.calls(), 1);
    }
}

#[tokio::test]
async fn trial_and_past_due_without_authoritative_stop_bound_fail_closed() {
    for state in [
        EntitlementState::Trial {
            trial_eligible: true,
        },
        EntitlementState::PastDue,
    ] {
        let mut scope = resolved(SourceClass::TrustedServer);
        scope.plan.state = state;
        let h = Harness::with(scope);
        assert_eq!(h.send(event()).await.0, 503);
        assert_eq!(h.writer.calls(), 0);
    }
}

#[tokio::test]
async fn obs_text_wrong_channel_is403_before_lookup_or_body_poll() {
    use std::sync::atomic::Ordering;
    let h = Harness::new(SourceClass::TrustedServer);
    for (name, value) in [
        ("x-metrilark-project", b"mlk_prod_sk_\xff".as_slice()),
        ("authorization", b"Bearer mlk_prod_pk_\xff".as_slice()),
    ] {
        for mixed in [false, true] {
            let (body, polls) = limits::scripted(vec![], true);
            let mut req = Request::builder()
                .method("POST")
                .uri(EVENTS_PATH)
                .body(body)
                .expect("request");
            if mixed {
                add_malformed_credentials(req.headers_mut());
            }
            req.headers_mut()
                .append(name, HeaderValue::from_bytes(value).expect("obs-text"));
            let (status, _, body) = call(&h.router, req).await;
            assert_eq!(status, 403);
            assert_eq!(body["code"], "wrong_key_type");
            assert_eq!(polls.load(Ordering::SeqCst), 0);
        }
    }
    assert_eq!(h.control.lookups(), 0);
    assert_eq!(h.writer.calls(), 0);
}
fn add_malformed_credentials(headers: &mut axum::http::HeaderMap) {
    for (name, value) in [
        ("x-metrilark-project", PUBLIC.as_bytes()),
        ("x-metrilark-project", b"\xff".as_slice()),
        ("authorization", b"Bearer invalid".as_slice()),
        ("authorization", b"\xff".as_slice()),
    ] {
        headers.append(name, HeaderValue::from_bytes(value).expect("header"));
    }
}
#[test]
fn credential_secret_storage_and_explicit_exposure_keep_debug_redacted() {
    use secrecy::ExposeSecret;
    for (channel, value) in [(KeyChannel::Public, PUBLIC), (KeyChannel::Backend, BACKEND)] {
        let credential = Credential::new(channel, EnvKind::Production, value.to_owned().into());
        assert_eq!(credential.expose_secret(), value);
        assert_eq!(format!("{credential:?}"), "Credential([redacted])");
        assert!(!format!("{credential:?}").contains(value));
    }
}
