//! Full expected.ingest comparisons through the actual Axum handler.
use super::{super::*, support::*};
use crate::journal::*;
use crate::{SourceClass, ids};
use axum::{body::Body, http::Request};
use serde_json::{Value, json};
use std::sync::Arc;

#[tokio::test(start_paused = true)]
async fn all_reproducible_golden_ingest_values_are_unchanged() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/contracts/fixtures/golden");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .expect("goldens")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    let mut cases = 0;
    let mut requests = 0;
    for path in files {
        let fixture: Value =
            serde_json::from_slice(&std::fs::read(&path).expect("fixture")).expect("json");
        // 12-replay exercises the worker replay protocol and has no ingest rows.
        if fixture["inputs"].is_null() {
            assert_eq!(fixture["case"], 12);
            continue;
        }
        requests += run(&fixture, &path.display().to_string()).await;
        cases += 1;
        if let Some(projects) = fixture["additional_projects"].as_array() {
            for project in projects {
                requests += run(project, &path.display().to_string()).await;
                cases += 1;
            }
        }
    }
    assert_eq!(cases, 55);
    assert_eq!(requests, 508);
}
async fn run(fixture: &Value, label: &str) -> usize {
    let h = Harness::new(SourceClass::TrustedServer);
    let inputs = fixture["inputs"].as_array().expect("inputs");
    let expected = fixture["expected"]["ingest"]
        .as_array()
        .expect("expected.ingest");
    assert_eq!(inputs.len(), expected.len());
    for (input, expected) in inputs.iter().zip(expected) {
        // Golden DTO semantics are replayed below the staging/global rates;
        // admission bursts are exercised separately in rate_limits.
        tokio::time::advance(std::time::Duration::from_secs(20)).await;
        let mut scope = scope(input, fixture);
        let source = scope.tenant.source_class;
        h.control.set_now(
            input["received_at"]
                .as_str()
                .expect("time")
                .parse()
                .expect("utc"),
        );
        h.writer.journal.clocks.set_utc(h.control.now());
        scope.fetched_at_utc = h.control.now();
        h.update(scope.clone());
        let response = call(&h.router, submitted(input, &scope)).await;
        let actual = project_response(input, response);
        assert_eq!(
            actual, *expected,
            "{label} seq={} source={source:?}",
            input["seq"]
        );
    }
    inputs.len()
}
fn scope(input: &Value, fixture: &Value) -> Resolved {
    let source = if input["source_class"] == "public_browser" {
        SourceClass::PublicBrowser
    } else {
        SourceClass::TrustedServer
    };
    let base = resolved(source);
    let project = &fixture["project"];
    let context = IngestContext {
        timezone: TimezoneState {
            timezone: project["timezone"]
                .as_str()
                .expect("zone")
                .parse()
                .expect("tz"),
            ..context().timezone
        },
        ..context()
    };
    Resolved {
        tenant: tenant(input, project, base.tenant),
        context: Arc::new(context),
        plan: PlanEntitlements {
            quota: None,
            ingest_allowed_from: Some("2020-01-01T00:00:00Z".parse().expect("time")),
            ..base.plan
        },
        ..base
    }
}
fn tenant(input: &Value, project: &Value, base: AuthorizedTenant) -> AuthorizedTenant {
    AuthorizedTenant {
        organization_id: project["organization_id"]
            .as_str()
            .expect("org")
            .parse()
            .expect("uuid"),
        project_id: project["project_id"]
            .as_str()
            .expect("project")
            .parse()
            .expect("uuid"),
        environment_id: project["environments"][input["environment"].as_str().expect("env")]
            .as_str()
            .expect("env")
            .parse()
            .expect("uuid"),
        env_kind: if input["environment"] == "staging" {
            EnvKind::Staging
        } else {
            EnvKind::Production
        },
        ..base
    }
}
fn submitted(input: &Value, scope: &Resolved) -> Request<Body> {
    let environment = if scope.tenant.env_kind == EnvKind::Staging {
        "stg"
    } else {
        "prod"
    };
    let builder = Request::builder()
        .method("POST")
        .uri(EVENTS_PATH)
        .header("content-type", "application/json");
    let builder = if scope.tenant.source_class == SourceClass::PublicBrowser {
        builder.header(
            "x-metrilark-project",
            ids::encode_public(environment, "pk", &[0; 16]).expect("pk"),
        )
    } else {
        builder.header(
            "authorization",
            format!(
                "Bearer {}",
                BACKEND.replacen("mlk_prod_", &format!("mlk_{environment}_"), 1)
            ),
        )
    };
    builder
        .body(Body::from(input["body"].to_string()))
        .expect("request")
}
fn project_response(
    input: &Value,
    (status, _, body): (u16, axum::http::HeaderMap, Value),
) -> Value {
    let mut projected = json!({"seq":input["seq"],"http_status":status});
    if status == 202 {
        projected["results"] = body["results"].clone();
    } else {
        let event = json!({"index":0,"event_id":input["body"]["event_id"],"status":if status==409{"conflict"}else{"rejected"},"code":body["code"]});
        // Golden README: singleton HTTP errors compare status/error_code;
        // the format does not carry Error.details. Assert this sole field-rule
        // case separately so the projection cannot hide missing details.
        if input["seq"] == 7 && input["body"].get("business_key").is_some() {
            assert_eq!(
                body["details"],
                json!({"fields":[{"path":"/business_key","code":"browser_source"}]})
            );
        }
        projected["results"] = json!([event]);
        projected["error_code"] = body["code"].clone();
    }
    projected
}
