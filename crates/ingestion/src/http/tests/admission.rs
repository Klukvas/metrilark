//! A refusal the control plane carries in `Resolved::admission` reaches the
//! client as its own status, code and `Retry-After`.
use super::{super::*, support::*};
use crate::SourceClass;

#[tokio::test]
async fn a_rate_limit_refusal_sends_its_60_seconds_to_the_header() {
    for source in [SourceClass::TrustedServer, SourceClass::PublicBrowser] {
        let scope = Resolved {
            admission: Some(RequestAdmission::Refused {
                code: RefusalCode::RateLimited,
                retry_after: 60,
            }),
            ..resolved(source)
        };
        let h = Harness::with(scope);
        let (status, headers, body) = h.send(event()).await;
        assert_eq!(status, 429, "{source:?}");
        assert_eq!(body["code"], "rate_limited", "{source:?}");
        assert_eq!(headers["retry-after"], "60", "{source:?}");
        assert_eq!(h.writer.calls(), 0, "{source:?}");
    }
}

#[tokio::test]
async fn scopes_serialize_exactly_and_explicit_scope_survives_defaulting() {
    use axum::body::to_bytes;
    for (scope, expected) in [
        (Scope::IpPrefix, "ip_prefix"),
        (Scope::Organization, "organization"),
        (Scope::Environment, "environment"),
        (Scope::Project, "project"),
    ] {
        assert_eq!(serde_json::to_value(scope).expect("scope"), expected);
        let response = HttpError::refused(RefusalCode::QuotaExceeded, 300)
            .scoped(scope)
            .scoped(Scope::Organization)
            .render(&crate::retry::FixedJitter::Center);
        assert_eq!(response.status(), 429);
        assert_eq!(response.headers()["retry-after"], "300");
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.expect("body"))
                .expect("json");
        assert_eq!(body["scope"], expected);
        assert_eq!(body["code"], "quota_exceeded");
        assert_eq!(
            body.as_object().expect("error").len(),
            3,
            "no usage, remaining or limit fields"
        );
    }
}

#[tokio::test]
async fn staging_step6_rate_limit_keeps_organization_scope_through_finish() {
    use crate::journal::{EnvKind, IngestContext, Step6Witness};
    let mut scope = resolved(SourceClass::TrustedServer);
    scope.tenant.env_kind = EnvKind::Staging;
    scope.context = Arc::new(IngestContext {
        step6: Some(Step6Witness::Refused {
            code: RefusalCode::RateLimited,
            retry_after: 60,
        }),
        ..scope.context.as_ref().clone()
    });
    let harness = Harness::with(scope);
    let mut request = request(SourceClass::TrustedServer, event().to_string());
    request.headers_mut().insert(
        axum::http::header::AUTHORIZATION,
        format!("Bearer {}", BACKEND.replacen("mlk_prod_", "mlk_stg_", 1))
            .parse()
            .expect("staging credential"),
    );
    let (status, headers, body) = call(&harness.router, request).await;
    assert_eq!(status, 429);
    assert_eq!(headers["retry-after"], "60");
    assert_eq!(body["code"], "rate_limited");
    assert_eq!(body["scope"], "organization");
    assert_eq!(body.as_object().expect("error").len(), 3);
    assert_eq!(harness.writer.calls(), 1, "the refusal was at step 6");
    assert!(harness.writer.journal.snapshot().records.is_empty());
}
