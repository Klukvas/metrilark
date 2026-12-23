//! Visitor and allowlist semantics: which field values survive and which are never formatted.

use super::*;

#[test]
fn nonmessage_debug_fields_are_rejected_without_formatting() {
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let calls = AtomicUsize::new(0);
        let value = Counted(&calls);
        let output = capture(format, || {
            tracing::warn!(
                request_id = ?value, event_id = ?value, project_id = ?value, environment_id = ?value,
                source_class = ?value, code = ?value, size_bytes = ?value, duration_ms = ?value,
                route = ?value, method = ?value, status = ?value, latency = ?value,
                service = ?value, version = ?value, listener = ?value, dependency = ?value,
                timeout_ms = ?value, location = ?value, build = ?value, error = ?value, panic = ?value, reason = ?value,
                timestamp = ?value, level = ?value, target = ?value, local_addr = ?value,
                name = ?value, fields = ?value, span = ?value, spans = ?value,
                "listening"
            );
            let span = tracing::info_span!("http_request",
                request_id = ?value, event_id = ?value, project_id = ?value, environment_id = ?value,
                source_class = ?value, code = ?value, size_bytes = ?value, duration_ms = ?value,
                route = ?value, method = ?value, status = ?value, latency = ?value,
                service = ?value, version = ?value, listener = ?value, dependency = ?value,
                timeout_ms = ?value, location = ?value, build = ?value, error = ?value, panic = ?value, reason = ?value,
                timestamp = ?value, level = ?value, target = ?value, local_addr = ?value,
                name = ?value, fields = ?value, span = ?value, spans = ?value
            );
            for key in redact::ALLOWED
                .iter()
                .copied()
                .filter(|key| *key != "message")
                .chain(redact::FORMATTER.iter().map(|(key, _)| *key))
                .chain(["name", "fields", "span", "spans"])
            {
                span.record(key, tracing::field::debug(&value));
            }
            span.in_scope(|| tracing::info!("listening"));
            tracing::warn!(code = %std::io::Error::other("canary_opaque"), "listening");
            tracing::info!(
                listener = "public",
                local_addr = "127.0.0.1:8123",
                status = 200,
                "listening"
            );
        });
        assert_eq!(calls.load(Ordering::Relaxed), 0, "{output}");
        assert!(!output.contains("canary_opaque"), "{output}");
        let captured = events(&output);
        assert_eq!(captured.len(), 4);
        assert_eq!(captured[2]["code"], redact::REDACTED);
        assert_eq!(captured[3]["listener"], "public");
        assert_eq!(captured[3]["local_addr"], "127.0.0.1:8123");
        assert_eq!(captured[3]["status"], 200);
    }
}

#[test]
fn span_message_debug_is_not_an_implicit_event_message() {
    let calls = AtomicUsize::new(0);
    let output = capture(LogFormat::Json, || {
        let span = tracing::info_span!("http_request", message = ?Counted(&calls));
        span.record("message", tracing::field::debug(Counted(&calls)));
        span.in_scope(|| tracing::info!("listening"));
    });
    assert_eq!(calls.load(Ordering::Relaxed), 0, "{output}");
    assert_eq!(events(&output)[0]["message"], "listening");
}

#[test]
fn i128_and_u128_are_numbers_or_redacted_never_debug_strings() {
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let unsigned = [
            (0u128, Some(serde_json::json!(0))),
            (123, Some(serde_json::json!(123))),
            (u64::MAX as u128, Some(serde_json::json!(u64::MAX))),
            (u64::MAX as u128 + 1, None),
            (u128::MAX, None),
        ];
        let signed = [
            (i128::MIN, None),
            (i64::MIN as i128, Some(serde_json::json!(i64::MIN))),
            (-1, Some(serde_json::json!(-1))),
            (u64::MAX as i128, Some(serde_json::json!(u64::MAX))),
            (u64::MAX as i128 + 1, None),
            (i128::MAX, None),
        ];
        let output = capture(format, || {
            for (value, _) in &unsigned {
                tracing::warn!(duration_ms = *value, code = *value, "listening");
            }
            for (value, _) in &signed {
                tracing::warn!(duration_ms = *value, code = *value, "listening");
            }
        });
        let captured = events(&output);
        assert_eq!(captured.len(), 11);
        for (event, expected) in captured.iter().zip(
            unsigned
                .iter()
                .map(|(_, expected)| expected)
                .chain(signed.iter().map(|(_, expected)| expected)),
        ) {
            assert_eq!(
                event["duration_ms"],
                expected
                    .clone()
                    .unwrap_or_else(|| serde_json::json!(redact::REDACTED)),
                "{event}"
            );
            assert_eq!(
                event["code"],
                redact::REDACTED,
                "numeric values cannot become code strings: {event}"
            );
        }
    }
}

#[test]
fn raw_field_names_have_the_same_visitor_semantics() {
    use std::fmt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Counted<'a>(&'a AtomicUsize);
    impl fmt::Debug for Counted<'_> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            self.0.fetch_add(1, Ordering::Relaxed);
            f.write_str("canary_raw_field")
        }
    }
    let count = AtomicUsize::new(0);
    let sink = Captured::default();
    tracing::subscriber::with_default(
        subscriber(LogFormat::Json, Some("trace"), sink.clone()).expect("subscriber"),
        || {
            r#tracing::r#warn!(r#message = ?Counted(&count), r#error = ?Counted(&count), r#reason = ?Counted(&count));
        },
    );
    // Message Debug is bounded at runtime; the source checker must reject
    // this explicit formatted field. Error/reason must never be formatted.
    assert_eq!(count.load(Ordering::Relaxed), 1);
    let output = sink.text();
    let event: Value = serde_json::from_str(output.trim()).expect("event");
    for key in ["message", "error", "reason"] {
        assert_eq!(event[key], redact::REDACTED);
    }
}

#[test]
fn private_local_addr_is_only_an_event_formatter_field() {
    use std::fmt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Counted<'a>(&'a AtomicUsize);
    impl fmt::Debug for Counted<'_> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            self.0.fetch_add(1, Ordering::Relaxed);
            f.write_str("canary_private_local_addr_debug")
        }
    }
    const ADDR: &str = "10.23.45.67:4321";
    let mut failures = Vec::new();
    for format in [LogFormat::Json, LogFormat::Pretty] {
        let sink = Captured::default();
        let mode = if matches!(format, LogFormat::Json) {
            writer::Mode::Json
        } else {
            writer::Mode::Pretty
        };
        let make = writer::RedactingMakeWriter::new(sink.clone(), mode);
        let mut writer = make.make_writer();
        writer.write_all(json!({"local_addr":ADDR,"fields":{"local_addr":ADDR,"ok":true,"none":null},"span":{"name":"http_request","local_addr":ADDR},"spans":[{"name":"http_request","local_addr":ADDR}]}).to_string().as_bytes()).expect("write");
        drop(writer);
        let output: Value = serde_json::from_str(sink.text().trim()).expect("writer event");
        for context in [&output["fields"], &output["span"], &output["spans"][0]] {
            if context["local_addr"] != redact::REDACTED {
                failures.push(format!("{format:?} writer {output}"));
            }
        }
        assert_eq!(output["local_addr"], ADDR);
        assert_eq!(output["fields"]["ok"], true);
        assert!(output["fields"]["none"].is_null());
        let calls = AtomicUsize::new(0);
        let counted = Counted(&calls);
        let sink = Captured::default();
        tracing::subscriber::with_default(
            subscriber(format, Some("trace"), sink.clone()).expect("subscriber"),
            || {
                tracing::info_span!("http_request", local_addr = ADDR)
                    .in_scope(|| tracing::info!("listening"));
                let late = tracing::info_span!("http_request", local_addr = tracing::field::Empty);
                late.record("local_addr", ADDR);
                late.in_scope(|| tracing::info!("listening"));
                let debug = tracing::info_span!("http_request",local_addr=?counted);
                debug.record("local_addr", tracing::field::debug(&counted));
                debug.in_scope(|| tracing::info!("listening"));
                tracing::info!(
                    local_addr = "127.0.0.1:8123",
                    listener = "public",
                    "listening"
                );
            },
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        let output = sink.text();
        let events: Vec<Value> = serde_json::Deserializer::from_str(&output)
            .into_iter::<Value>()
            .map(|event| event.expect("native event"))
            .collect();
        assert_eq!(events.len(), 4);
        for event in &events[..3] {
            if event["span"]["local_addr"] != redact::REDACTED {
                failures.push(format!("{format:?} native {event}"));
            }
        }
        assert_eq!(events[3]["local_addr"], "127.0.0.1:8123");
        assert_eq!(events[3]["listener"], "public");
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn route_and_method_always_use_their_exact_fallbacks() {
    for input in [
        serde_json::json!(false),
        serde_json::json!(1),
        serde_json::json!("[redacted]"),
    ] {
        let output = redact::redact_json_line(
            &serde_json::json!({ "route": input, "method": input }).to_string(),
        );
        let event: Value = serde_json::from_str(&output).expect("event");
        assert_eq!(event["route"], routes::UNMATCHED, "{output}");
        assert_eq!(event["method"], "OTHER", "{output}");
    }
}

#[test]
fn presence_filter_does_not_format_debug_values() {
    let calls = AtomicUsize::new(0);
    let sink = Captured::default();
    let subscriber = subscriber(
        LogFormat::Json,
        Some("off,[http_request{error}]=info"),
        sink.clone(),
    )
    .expect("presence is metadata-only");
    tracing::subscriber::with_default(subscriber, || {
        tracing::info_span!("http_request", error = ?Counted(&calls))
            .in_scope(|| tracing::info!("listening"));
    });
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert_eq!(events(&sink.text()).len(), 1);
}
