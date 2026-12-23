//! Privacy tests grouped by what they protect. Each test drives the real
//! subscriber, writer or text scanner, never a copy of their logic.

mod diagnostics;
mod emails;
mod fields;
mod headers;
mod ip_addresses;
mod route_templates;
mod strict_shapes;
mod targets;
mod tokens;
mod writer_shapes;

use super::samples::Captured;
use super::*;
use serde_json::{Value, json};
use std::fmt;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Runs `emit` under the production subscriber at `trace`; returns its output.
pub(super) fn capture(format: LogFormat, emit: impl FnOnce()) -> String {
    let sink = Captured::default();
    let subscriber = subscriber(format, Some("trace"), sink.clone()).expect("subscriber");
    tracing::subscriber::with_default(subscriber, emit);
    sink.text()
}

/// Splits JSON or Pretty output into events.
pub(super) fn events(output: &str) -> Vec<Value> {
    serde_json::Deserializer::from_str(output)
        .into_iter::<Value>()
        .map(|item| item.expect("safe JSON/Pretty event"))
        .collect()
}

/// A `Debug` value that counts how often it is formatted.
pub(super) struct Counted<'a>(pub(super) &'a AtomicUsize);

impl fmt::Debug for Counted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fetch_add(1, Ordering::Relaxed);
        f.write_str("canary_opaque")
    }
}

pub(super) fn writer_mode(format: LogFormat) -> writer::Mode {
    match format {
        LogFormat::Json => writer::Mode::Json,
        LogFormat::Pretty => writer::Mode::Pretty,
    }
}

/// Pushes one already-serialised line through the redacting writer.
pub(super) fn write_value(format: LogFormat, input: &Value) -> Value {
    let sink = Captured::default();
    let make = writer::RedactingMakeWriter::new(sink.clone(), writer_mode(format));
    let mut writer = make.make_writer();
    writer
        .write_all(input.to_string().as_bytes())
        .expect("write");
    drop(writer);
    serde_json::from_str(sink.text().trim()).expect("nonempty writer output")
}

/// The three text sinks: `redact_text`, `redact_diagnostic` and the Text writer.
pub(super) fn text_outputs(text: &str) -> [String; 3] {
    let sink = Captured::default();
    let make = writer::RedactingMakeWriter::new(sink.clone(), writer::Mode::Text);
    let mut writer = make.make_writer();
    writer.write_all(text.as_bytes()).expect("write");
    drop(writer);
    [
        redact::redact_text(text).into_owned(),
        redact::redact_diagnostic(text),
        sink.text(),
    ]
}

/// Publishes `templates` as registered routes and logs each one in a span.
pub(super) fn route_events(format: LogFormat, templates: &[&'static str]) -> Vec<Value> {
    let (reader, publisher) = routes::registry();
    publisher
        .publish(templates.iter().copied())
        .expect("publish");
    let sink = Captured::default();
    tracing::subscriber::with_default(
        subscriber_with_routes(format, Some("trace"), sink.clone(), reader).expect("subscriber"),
        || {
            for &route in templates {
                tracing::info_span!("http_request", route)
                    .in_scope(|| tracing::info!(route, "listening"));
            }
        },
    );
    events(&sink.text())
}

/// The `log` crate bridge is process-global: install it once for every test.
pub(super) fn log_bridge() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| tracing_log::LogTracer::init().expect("first log bridge"));
}
