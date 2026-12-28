//! In-memory decision smoke only: HTTP transport and visitor enrichment are separate.
use super::*;
use super::{fake::*, test_support::*};
use crate::{
    SourceClass,
    validation::{EventValidator, split_body},
};
use serde_json::{Value, json};

#[tokio::test]
async fn golden_expected_ingest_smoke_without_changing_fixtures() {
    for name in ["01-basic-counters", "21-dedup-order"] {
        run_golden(name).await;
    }
}
async fn run_golden(name: &str) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../docs/contracts/fixtures/golden/{name}.json"));
    let fixture: Value =
        serde_json::from_slice(&std::fs::read(path).expect("fixture")).expect("JSON");
    let writer = journal();
    let inputs = fixture["inputs"].as_array().expect("inputs");
    let expected = fixture["expected"]["ingest"].as_array().expect("expected");
    assert_eq!(inputs.len(), expected.len());
    for (submitted, expected) in inputs.iter().zip(expected) {
        let input = golden_input(submitted, &fixture, &writer);
        writer.clocks.set_utc(
            submitted["received_at"]
                .as_str()
                .expect("time")
                .parse()
                .expect("UTC"),
        );
        let output = writer.write(input).await.expect("write");
        assert_eq!(golden_response(submitted, output), *expected, "{name}");
    }
}

fn golden_input(submitted: &Value, fixture: &Value, writer: &FakeJournal) -> WriteInput {
    let source = if submitted["source_class"] == "public_browser" {
        SourceClass::PublicBrowser
    } else {
        SourceClass::TrustedServer
    };
    let tenant = golden_tenant(submitted, fixture, source);
    let project = &fixture["project"];
    let context = IngestContext {
        timezone: TimezoneState {
            timezone: project["timezone"]
                .as_str()
                .expect("zone")
                .parse()
                .expect("Tz"),
            ..context().timezone
        },
        ..context()
    };
    let body = submitted["body"].to_string();
    let raw = split_body(body.as_bytes()).expect("body");
    let validator = EventValidator::new().expect("validator");
    let candidates = raw
        .events
        .iter()
        .enumerate()
        .map(|(index, raw)| match validator.validate(raw.get(), source) {
            Ok(event) => {
                Candidate::prepare(index as u16, &event, &tenant, &context, &ring(1), None)
            }
            Err(error) => Candidate {
                index: index as u16,
                event_id: serde_json::from_str::<Value>(raw.get()).expect("JSON")["event_id"]
                    .as_str()
                    .map(str::to_owned),
                prepared: Err(error),
            },
        })
        .collect();
    WriteInput {
        body_completed: writer.clocks.monotonic(),
        tenant,
        context: std::sync::Arc::new(context),
        visitor_input: VisitorInput::new(None, None, ua()),
        candidates,
        diagnostic: false,
    }
}
fn golden_tenant(submitted: &Value, fixture: &Value, source: SourceClass) -> AuthorizedTenant {
    let project = &fixture["project"];
    AuthorizedTenant {
        organization_id: project["organization_id"]
            .as_str()
            .expect("org")
            .parse()
            .expect("UUID"),
        project_id: project["project_id"]
            .as_str()
            .expect("project")
            .parse()
            .expect("UUID"),
        environment_id: project["environments"][submitted["environment"].as_str().expect("env")]
            .as_str()
            .expect("env")
            .parse()
            .expect("UUID"),
        ..tenant(source)
    }
}
fn golden_result(result: &EventResult, source: &Value) -> Value {
    let mut value = json!({"index":result.index,"event_id":result.event_id});
    let fields = match &result.outcome {
        EventOutcome::Accepted { accepted_at, .. } => {
            json!({"status":"accepted","accepted_at":accepted_at})
        }
        EventOutcome::Duplicate {
            accepted_at,
            original_event_id,
            business_key_duplicate,
        } => {
            let mut fields = json!({"status":"duplicate","accepted_at":accepted_at});
            if *business_key_duplicate {
                fields["code"] = json!("business_key_duplicate");
                fields["original_event_id"] = json!(original_event_id);
            }
            fields
        }
        EventOutcome::Shed => unreachable!("the journal never sheds"),
        EventOutcome::Conflict => json!({"status":"conflict","code":"event_conflict"}),
        EventOutcome::Rejected(error) => {
            json!({"status":"rejected","code":error.code})
        }
    };
    value
        .as_object_mut()
        .expect("object")
        .extend(fields.as_object().expect("fields").clone());
    if source == "public_browser" {
        value.as_object_mut().expect("object").remove("accepted_at");
    }
    if value["event_id"].is_null() {
        value.as_object_mut().expect("object").remove("event_id");
    }
    value
}

// This is the golden ingest projection, not a running HTTP endpoint. Golden
// ingest omits details; privacy fixtures verify field violations independently.
fn golden_response(submitted: &Value, output: WriteOutput) -> Value {
    let single = !submitted["body"]["events"].is_array();
    let (status, code) = match output.events.first().map(|result| &result.outcome) {
        Some(EventOutcome::Rejected(error)) if single => (error.http_status, Some(error.code)),
        Some(EventOutcome::Conflict) if single => (409, Some("event_conflict")),
        _ => (202, None),
    };
    let results: Vec<_> = output
        .events
        .iter()
        .map(|result| golden_result(result, &submitted["source_class"]))
        .collect();
    let mut response = json!({"seq":submitted["seq"], "http_status":status, "results":results});
    if let Some(code) = code {
        response["error_code"] = json!(code);
    }
    response
}
