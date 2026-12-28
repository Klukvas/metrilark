//! Full expected.ingest comparisons through the actual Axum handler.
use super::{super::*, support::*};
use crate::journal::*;
use crate::{
    SourceClass, ids,
    record::{BillClass, JournalRecord},
};
use axum::{body::Body, http::Request};
use serde_json::{Value, json};
use std::sync::Arc;

fn case_files(set: &str) -> Vec<std::path::PathBuf> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/contracts/fixtures")
        .join(set);
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .expect("cases")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    files
}

/// ADR-0011: every signal is journaled with its pair under the class outside
/// quota and metrics; every event next to it keeps its class and its payload
/// without the pair.
#[tokio::test(start_paused = true)]
async fn engagement_cases_are_ingested_as_expected_and_never_billed() {
    let (mut signals, mut events) = (0, 0);
    for path in case_files("engagement") {
        let fixture: Value =
            serde_json::from_slice(&std::fs::read(&path).expect("fixture")).expect("json");
        for record in run(&fixture, &path.display().to_string()).await {
            let payload: Value = serde_json::from_slice(&record.payload).expect("payload");
            let pair = (
                payload.get("pageview_id").is_some(),
                payload.get("engaged_ms").is_some(),
            );
            match record.bill_class {
                BillClass::Diagnostic => {
                    assert_eq!(pair, (true, true), "{}", record.event_id);
                    assert!(payload["visitor_id"].is_null(), "{}", record.event_id);
                    assert_eq!(payload["device_type"], "unknown");
                    signals += 1;
                }
                BillClass::Billable => {
                    assert_eq!(pair, (false, false), "{}", record.event_id);
                    events += 1;
                }
                // The harness sends no User-Agent.
                BillClass::Bot => panic!("{} classified as a bot", record.event_id),
            }
            assert_eq!(record.payload_format, 1);
        }
    }
    assert_eq!((signals, events), (39, 39));
}

#[tokio::test(start_paused = true)]
async fn all_reproducible_golden_ingest_values_are_unchanged() {
    let files = case_files("golden");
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
        requests += inputs_of(&fixture);
        run(&fixture, &path.display().to_string()).await;
        cases += 1;
        if let Some(projects) = fixture["additional_projects"].as_array() {
            for project in projects {
                requests += inputs_of(project);
                run(project, &path.display().to_string()).await;
                cases += 1;
            }
        }
    }
    assert_eq!(cases, 55);
    assert_eq!(requests, 508);
}
fn inputs_of(fixture: &Value) -> usize {
    fixture["inputs"].as_array().expect("inputs").len()
}
/// Replays the inputs over HTTP and returns what the journal holds then.
async fn run(fixture: &Value, label: &str) -> Vec<JournalRecord> {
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
    h.writer.journal.snapshot().records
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
