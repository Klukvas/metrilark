use super::{super::*, limits::scripted, support::*};
use crate::SourceClass;
use crate::journal::*;
use axum::{body::Body, http::Request};
use secrecy::ExposeSecret;
use serde_json::json;
use std::sync::{Arc, Mutex, atomic::Ordering};

const ROTATED_PUBLIC: &str = "mlk_prod_pk_zzzzzzzzzzzzzzzzzzzzzzzzzwnne140g";

// Distinct current/rotated public credentials and the backend key resolve to
// one environment snapshot. Unknown credentials never acquire that scope.
struct EnvironmentControl(Mutex<Resolved>);
impl ControlPlane for EnvironmentControl {
    async fn lookup(&self, credential: &Credential) -> Lookup {
        let source = match (credential.channel, credential.expose_secret()) {
            (KeyChannel::Public, PUBLIC | ROTATED_PUBLIC) => SourceClass::PublicBrowser,
            (KeyChannel::Backend, BACKEND) => SourceClass::TrustedServer,
            _ => return Lookup::Unknown,
        };
        let snapshot = self.0.lock().expect("environment").clone();
        Lookup::Resolved(Resolved {
            tenant: AuthorizedTenant {
                source_class: source,
                ..snapshot.tenant
            },
            key_channel: credential.channel,
            ..snapshot
        })
    }
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        now()
    }
}
fn credential_request(key: &str, body: Body) -> Request<Body> {
    if key == BACKEND {
        request(SourceClass::TrustedServer, body)
    } else {
        Request::builder()
            .method("POST")
            .uri(format!("{EVENTS_PATH}?pid={key}"))
            .header("content-type", "text/plain;charset=UTF-8")
            .body(body)
            .expect("request")
    }
}
#[tokio::test]
async fn environment_pause_covers_current_rotated_and_backend_without_read_or_write() {
    let control = Arc::new(EnvironmentControl(Mutex::new(Resolved {
        ingest_paused_at: Some(now()),
        // No admission grant: the lookup pause must win before step 0b.
        admission: None,
        ..resolved(SourceClass::PublicBrowser)
    })));
    let writer = Arc::new(Writer::new());
    let router = ingest_router(writer.clone(), control.clone(), ring()).expect("router");
    for key in [PUBLIC, ROTATED_PUBLIC, BACKEND] {
        let (body, polls) = scripted(vec![], true);
        let (status, headers, body) = call(&router, credential_request(key, body)).await;
        assert_eq!(status, 429);
        assert_eq!(headers["retry-after"], "300");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(
            body,
            json!({"code":"quota_exceeded",
            "message":"Ingestion is currently unavailable for this plan.","scope":"organization"})
        );
        assert_eq!(polls.load(Ordering::SeqCst), 0);
    }
    assert_eq!(writer.calls(), 0);
    assert!(writer.journal.snapshot().records.is_empty());
    // Resume is visible on the next lookup, using the same router and keys.
    *control.0.lock().expect("environment") = resolved(SourceClass::PublicBrowser);
    for key in [PUBLIC, ROTATED_PUBLIC, BACKEND] {
        let (status, _, _) = call(
            &router,
            credential_request(key, Body::from(event().to_string())),
        )
        .await;
        assert_eq!(status, 202);
    }
    assert_eq!(writer.calls(), 3);
    // The public IDs share a dedup domain; backend source has its own domain.
    assert_eq!(writer.journal.snapshot().records.len(), 2);
}

#[tokio::test]
async fn unknown_valid_credential_is_401_even_when_known_environment_is_paused() {
    let control = Arc::new(EnvironmentControl(Mutex::new(Resolved {
        ingest_paused_at: Some(now()),
        ..resolved(SourceClass::PublicBrowser)
    })));
    let writer = Arc::new(Writer::new());
    let router = ingest_router(writer.clone(), control, ring()).expect("router");
    let (body, polls) = scripted(vec![], true);
    let unknown = "mlk_stg_pk_000g40r40m30e209185gr38e1wgt96pd8";
    let (status, headers, body) = call(&router, credential_request(unknown, body)).await;
    assert_eq!(status, 401);
    assert_eq!(body["code"], "unauthorized");
    assert!(!headers.contains_key("retry-after"));
    assert_eq!(polls.load(Ordering::SeqCst), 0);
    assert_eq!(writer.calls(), 0);
    assert!(writer.journal.snapshot().records.is_empty());
}

#[tokio::test]
async fn pause_preserves_auth_and_media_errors_without_body_poll() {
    let h = Harness::with(Resolved {
        ingest_paused_at: Some(now()),
        ..resolved(SourceClass::TrustedServer)
    });
    for (header, value, status, code) in [
        ("authorization", "Bearer invalid", 401, "unauthorized"),
        (
            "authorization",
            "Bearer mlk_prod_pk_",
            403,
            "wrong_key_type",
        ),
        (
            "content-type",
            "application/xml",
            415,
            "unsupported_media_type",
        ),
        ("content-encoding", "gzip", 415, "unsupported_media_type"),
    ] {
        let (body, polls) = scripted(vec![], true);
        let mut req = request(SourceClass::TrustedServer, body);
        req.headers_mut()
            .insert(header, value.parse().expect("header"));
        let (actual, headers, body) = call(&h.router, req).await;
        assert_eq!(actual, status);
        assert_eq!(body["code"], code);
        assert!(!headers.contains_key("retry-after"));
        assert_eq!(polls.load(Ordering::SeqCst), 0);
    }
    assert_eq!(h.writer.calls(), 0);
    assert!(h.writer.journal.snapshot().records.is_empty());
}

/// 2-24 / 3-06: a bound diagnostic token on a paused environment gets the same
/// 429 as ordinary traffic. An invalid token is refused before the pause.
#[tokio::test]
async fn a_bound_diagnostic_request_on_a_paused_environment_gets_the_pause_answer() {
    use super::diagnostic_limits::KNOWN;
    let token = crate::ids::encode_public("prod", "dt", &[9; 16]).unwrap();
    for source in [SourceClass::TrustedServer, SourceClass::PublicBrowser] {
        let h = Harness::with(Resolved {
            ingest_paused_at: Some(now()),
            ..resolved(source)
        });
        h.control.set_diagnostic_lookup(KNOWN);
        let (body, polls) = scripted(vec![], true);
        let req = match source {
            SourceClass::TrustedServer => {
                let mut req = request(source, body);
                req.headers_mut()
                    .insert("x-metrilark-diagnostic", token.parse().expect("header"));
                req
            }
            SourceClass::PublicBrowser => Request::builder()
                .method("POST")
                .uri(format!("{EVENTS_PATH}?pid={PUBLIC}&dt={token}"))
                .header("content-type", "text/plain;charset=UTF-8")
                .body(body)
                .expect("request"),
        };
        let (status, headers, body) = call(&h.router, req).await;
        assert_eq!(status, 429, "{source:?}");
        assert_eq!(body["code"], "quota_exceeded");
        assert_eq!(headers["retry-after"], "300");
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        assert_eq!(h.writer.calls(), 0);
    }
    let h = Harness::with(resolved(SourceClass::TrustedServer));
    let (body, polls) = scripted(vec![], true);
    let mut req = request(SourceClass::TrustedServer, body);
    req.headers_mut()
        .insert("x-metrilark-diagnostic", "any".parse().expect("header"));
    let (status, headers, body) = call(&h.router, req).await;
    assert_eq!(status, 400);
    assert_eq!(body["code"], "diagnostic_token_invalid");
    assert!(!headers.contains_key("retry-after"));
    assert_eq!(polls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn deletion_and_project_or_organization_hold_take_priority_over_pause() {
    for (project_state, organization_hold) in [
        (ProjectState::Deleted, false),
        (ProjectState::Suspended, false),
        (ProjectState::Hold, false),
        (ProjectState::Active, true),
    ] {
        let h = Harness::with(Resolved {
            project_state,
            organization_hold,
            ingest_paused_at: Some(now()),
            ..resolved(SourceClass::TrustedServer)
        });
        let (body, polls) = scripted(vec![], true);
        let (status, headers, body) =
            call(&h.router, request(SourceClass::TrustedServer, body)).await;
        assert_eq!(status, 410);
        assert_eq!(body["code"], "project_unavailable");
        assert!(!headers.contains_key("retry-after"));
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        assert_eq!(h.writer.calls(), 0);
    }
}
