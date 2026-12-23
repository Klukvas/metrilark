mod support;
use metrilark_ingestion::{Rejection, privacy::*, validation::*};
use serde_json::{Value, json};
use support::*;

#[test]
fn every_privacy_case_matches_full_expected() {
    let validator = EventValidator::new().expect("valid fixture value");
    let mut files: Vec<_> = std::fs::read_dir(fixtures().join("privacy"))
        .expect("valid fixture value")
        .map(|e| e.expect("valid fixture value").path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    let mut tested = 0;
    let mut discovered = 0;
    for file in files {
        let document: Value =
            serde_json::from_slice(&std::fs::read(&file).expect("valid fixture value"))
                .expect("valid fixture value");
        let cases = document["cases"].as_array().expect("valid fixture value");
        assert!(!cases.is_empty());
        discovered += cases.len();
        let before_file = tested;
        for case in cases {
            let name = file
                .file_name()
                .expect("valid fixture value")
                .to_str()
                .expect("valid fixture value");
            let actual = evaluate(name, &case["input"], &case["expected"], &validator);
            assert_eq!(actual, case["expected"], "{name}/{}", case["id"]);
            tested += 1;
        }
        assert_eq!(tested - before_file, cases.len());
        eprintln!(
            "privacy {}: {}/{}; exclusions: none",
            file.file_name()
                .expect("valid fixture value")
                .to_string_lossy(),
            tested - before_file,
            cases.len()
        );
    }
    assert_eq!(tested, discovered);
    assert!(tested > 0);
    eprintln!("privacy: {tested}/{discovered} cases; exclusions: none");
}
fn evaluate(name: &str, input: &Value, expected: &Value, validator: &EventValidator) -> Value {
    match name {
        "url.json" | "url_query.json" | "url_segments.json" => url_case(input),
        "url_transport.json" => transport_case(input),
        "pii_keys.json" | "pii_values.json" => {
            json!({"properties": metrilark_ingestion::pii::clean_properties(input["properties"].as_object().expect("valid fixture value"))})
        }
        "referrer.json" => referrer_case(input, expected),
        "templates.json" => {
            let url = clean_url(input["url"].as_str().expect("valid fixture value"))
                .expect("valid fixture value");
            assert_url_idempotent(&url);
            json!({"stage1_path": url.path, "stage2_path": apply_templates(&url.path, &strings(&input["templates"]))})
        }
        "fingerprint.json" => fingerprint_case(input),
        "limits.json" | "properties.json" | "business_key.json" => {
            event_case(input, expected, validator)
        }
        _ => panic!("unhandled fixture file: {name}"),
    }
}
fn url_case(input: &Value) -> Value {
    match clean_url(input["url"].as_str().expect("valid fixture value")) {
        Ok(url) => {
            assert_url_idempotent(&url);
            let canonical = url.canonical();

            json!({"stored": url, "canonical": canonical})
        }
        Err(error) => {
            let mut value = json!({"error_code": error.code});
            if let Some(details) = error.details {
                value["field_code"] = json!(details.fields[0].code);
            }
            value
        }
    }
}
fn assert_url_idempotent(url: &CleanUrl) {
    let repeated = clean_url(&url.canonical()).expect("computed canonical URL must parse");
    assert_eq!(
        &repeated, url,
        "computed stage-one output must be idempotent"
    );
}
fn transport_case(input: &Value) -> Value {
    let raw = input["sdk_url"].as_str();
    let actual = if let Some(raw) = raw {
        let url = clean_url(raw).expect("valid SDK fixture URL");
        assert_url_idempotent(&url);
        url
    } else {
        serde_json::from_value(input["prepared_url"].clone()).expect("valid prepared fixture URL")
    };
    let (transport, prepared) = fixture_transport(&actual);
    if let Some(transport) = &transport {
        assert!(transport.len() <= 2048);
        let repeated = clean_url(transport).expect("transport must parse");
        assert_eq!(json!(repeated), prepared);
        assert_url_idempotent(&repeated);
    }
    json!({
        "transport_bytes": transport.as_ref().map(String::len),
        "transport": transport,
        "prepared": prepared,
        "input_bytes": raw.map(str::len),
        "canonical_bytes": actual.canonical().len(),
    })
}
// SDK transport is only a fixture reference here; ingestion exposes stage one.
fn fixture_transport(url: &CleanUrl) -> (Option<String>, Value) {
    let mut prepared = json!(url);
    for remove in std::iter::once(None).chain(PARAMS.into_iter().rev().map(Some)) {
        if let Some(name) = remove {
            prepared[name] = Value::Null;
        }
        let candidate = fixture_transport_candidate(&prepared);
        if candidate.len() > 2048 {
            continue;
        }
        let stable = clean_url(&candidate).is_ok_and(|url| json!(url) == prepared);
        return (stable.then_some(candidate), prepared);
    }
    (None, prepared)
}
fn fixture_transport_candidate(prepared: &Value) -> String {
    let path = prepared["path"].as_str().expect("fixture path");
    let base = prepared["host"]
        .as_str()
        .map_or_else(|| path.to_owned(), |host| format!("https://{host}{path}"));
    let query = PARAMS
        .into_iter()
        .filter_map(|name| {
            prepared[name]
                .as_str()
                .map(|value| format!("{name}={}", fixture_transport_value(value)))
        })
        .collect::<Vec<_>>()
        .join("&");
    if query.is_empty() {
        base
    } else {
        format!("{base}?{query}")
    }
}
fn fixture_transport_value(value: &str) -> String {
    value
        .chars()
        .map(|character| match character {
            ' ' => "+".into(),
            '%' | '&' | '#' | '+' | '\\' | '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' => character
                .to_string()
                .as_bytes()
                .iter()
                .map(|byte| format!("%{byte:02X}"))
                .collect(),
            _ => character.to_string(),
        })
        .collect()
}
fn referrer_case(input: &Value, expected: &Value) -> Value {
    let raw = input["referrer"].as_str().expect("valid fixture value");
    let host = referrer(raw);
    let mut result = json!({"stage1": host});
    if expected.get("source").is_some() {
        result["source"] = json!(referrer_source(
            host.as_deref(),
            raw.starts_with("android-app:")
        ));
    }
    if input.get("project_domains").is_some() {
        result["stage2"] = json!(internal_referrer(
            host.as_deref(),
            &saved_domains(&input["project_domains"])
        ));
    }
    result
}
fn fingerprint_case(input: &Value) -> Value {
    let event = serde_json::from_value(input["body"].clone()).expect("valid fixture value");
    let stage1 = stage_one(&event).expect("valid fixture value");
    if let Some(url) = &stage1.url {
        assert_url_idempotent(url);
    }
    let stage2: Vec<_> = input["requests"].as_array().expect("valid fixture value").iter().map(|request| {
        json!({"referrer_host": internal_referrer(stage1.referrer_host.as_deref(), &saved_domains(&request["project_domains"])), "path": stage1.url.as_ref().map(|url| apply_templates(&url.path, &strings(&request["path_templates"])))})
    }).collect();
    json!({"stage1": stage1, "stage2": stage2})
}
fn event_case(input: &Value, expected: &Value, validator: &EventValidator) -> Value {
    let raw = input["raw_event"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| serde_json::to_string(&input["event"]).expect("valid fixture value"));
    let evaluated = validator
        .validate(&raw, source(&input["source_class"]))
        .and_then(|event| {
            let stage1 = stage_one(&event)?;
            hostname_check(&stage1, input)?;
            if let Some(url) = &stage1.url {
                assert_url_idempotent(url);
            }
            Ok(event)
        });
    let mut actual = match evaluated {
        Ok(_) => json!({"result": "accepted"}),
        Err(error) => refusal(error),
    };
    if expected.get("schema_valid").is_some() {
        actual["schema_valid"] = json!(validator.schema_valid(&input["event"]));
    }
    actual
}
fn hostname_check(stage1: &StageOne, input: &Value) -> Result<(), Rejection> {
    check_project(
        input["event"]["name"].as_str().unwrap_or(""),
        stage1,
        input["origin"].as_str(),
        source(&input["source_class"]),
        &ProjectSettings {
            production: input["environment"] != "staging",
            hostname_filter: input["hostname_filter"] == true,
            project_domains: saved_domains(&input["project_domains"]),
            ..ProjectSettings::default()
        },
    )
}
fn saved_domains(raw: &Value) -> Vec<String> {
    // Fixture inputs precede settings persistence; production settings are canonical.
    strings(raw)
        .iter()
        .map(|host| normalize_hostname(host).expect("valid fixture hostname"))
        .collect()
}
fn refusal(error: Rejection) -> Value {
    let mut result =
        json!({"result": "rejected", "http_status": error.http_status, "error_code": error.code});
    if let Some(details) = error.details {
        result["details"] = json!(details);
    }
    result
}
