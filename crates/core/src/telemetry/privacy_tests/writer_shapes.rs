//! The writer accepts formatter keys only with the exact formatter shape.

use super::*;

#[test]
fn container_context_cannot_launder_span_names() {
    let input = json!({"fields":{"level":"INFO","target":"metrilark_core","timestamp":"2026-11-13T00:00:00Z","name":"customer_slug","span":{"name":"customer_slug"},"spans":[{"name":"customer_slug"}],"fields":{"name":"customer_slug"},"request_id":"550e8400-e29b-41d4-a716-446655440000","status":200,"ok":true,"none":null,"other":42,"blob":{"name":"customer_slug"}},"span":{"name":"http_request","fields":{"name":"customer_slug"}},"spans":[{"name":"http2_request"}],"unexpected":{"span":{"name":"customer_slug"}}});
    let mut failures = Vec::new();
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let output = write_value(format, &input);
        if output.to_string().contains("customer_slug") {
            failures.push(format!("{format:?} {output}"));
        }
        for key in [
            "name",
            "span",
            "spans",
            "fields",
            "other",
            "blob",
            "level",
            "target",
            "timestamp",
        ] {
            if output["fields"][key] != redact::REDACTED {
                failures.push(format!("{format:?} fields.{key}: {output}"));
            }
        }
        assert_eq!(
            output["fields"]["request_id"],
            "550e8400-e29b-41d4-a716-446655440000"
        );
        assert_eq!(output["fields"]["status"], 200);
        assert_eq!(output["fields"]["ok"], true);
        assert!(output["fields"]["none"].is_null());
        assert_eq!(output["span"]["name"], "http_request");
        assert_eq!(output["spans"][0]["name"], "http2_request");
        let invalid = write_value(
            format,
            &json!({"fields":[{"name":"customer_slug"}],"span":[{"name":"customer_slug"}],"spans":{"name":"customer_slug"}}),
        );
        for key in ["fields", "span", "spans"] {
            if invalid[key] != redact::REDACTED {
                failures.push(format!("{format:?} invalid {invalid}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn native_span_names_require_clear_snake_case() {
    let mut failures = Vec::new();
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let sink = Captured::default();
        tracing::subscriber::with_default(
            subscriber(format, Some("trace"), sink.clone()).expect("subscriber"),
            || {
                tracing::info_span!("123456789").in_scope(|| tracing::info!("listening"));
                tracing::info_span!("http_request").in_scope(|| tracing::info!("listening"));
                tracing::info_span!("http2_request").in_scope(|| tracing::info!("listening"));
            },
        );
        let output = sink.text();
        let events: Vec<Value> = serde_json::Deserializer::from_str(&output)
            .into_iter::<Value>()
            .map(|event| event.expect("event"))
            .collect();
        assert_eq!(events.len(), 3);
        if events[0]["span"]["name"] != redact::REDACTED {
            failures.push(format!("{format:?} {output}"));
        }
        assert_eq!(events[1]["span"]["name"], "http_request");
        assert_eq!(events[2]["span"]["name"], "http2_request");
        for name in ["_private", "http__request", "http_request_", "123456789"] {
            if redact::has_formatter_shape("name", name, true) {
                failures.push(format!("accepted {name}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn timestamps_require_ascii_utc_calendar_values() {
    use tracing_subscriber::fmt::{
        format::Writer,
        time::{FormatTime, SystemTime},
    };
    let mut actual = String::new();
    SystemTime
        .format_time(&mut Writer::new(&mut actual))
        .expect("real formatter timestamp");
    let mut failures = Vec::new();
    for format in [LogFormat::Json, LogFormat::Pretty] {
        for stamp in [
            actual.as_str(),
            "2000-02-29T23:59:59Z",
            "2024-02-29T00:00:00.123456789Z",
            "1900-02-28T00:00:00.0Z",
            "9999-12-31T23:59:59Z",
        ] {
            assert_eq!(
                write_value(format, &json!({"timestamp":stamp}))["timestamp"],
                stamp,
                "positive timestamp {stamp}"
            );
        }
        for stamp in [
            "2026-99-99T29:99:99Z",
            "2025-02-29T00:00:00Z",
            "1900-02-29T00:00:00Z",
            "2100-02-29T00:00:00Z",
            "2026-04-31T00:00:00Z",
            "2026-01-00T00:00:00Z",
            "2026-01-01T24:00:00Z",
            "2026-01-01T00:60:00Z",
            "2026-01-01T00:00:60Z",
            "٢٠٢٦-11-13T00:00:00Z",
            "2026-01-01T00:00:00.1234567890Z",
            "2026-01-01T00:00:00.Z",
            "2026-01-01T00:00:00+00:00",
        ] {
            let output = write_value(format, &json!({"timestamp":stamp}));
            if output["timestamp"] != redact::REDACTED {
                failures.push(format!("{format:?} {stamp} -> {output}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
