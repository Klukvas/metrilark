//! The allow-list: a Sentry event is built from these values and no others.

use std::borrow::Cow;

use sentry::protocol::{Event, Level};
use serde_json::Value;

use crate::telemetry::redact::REDACTED;

/// What the process knows about itself. Neither a host name nor an id.
#[derive(Debug)]
pub(super) struct Origin {
    pub service: &'static str,
    pub release: String,
    pub environment: &'static str,
}

/// Message, code and location: the grouping and the rate cap key. Cheap, so
/// the cap is asked before an event is built.
pub(super) fn fingerprint(safe: &Value) -> [String; 3] {
    let text = |key: &str| safe.get(key).and_then(printable);
    [
        text("message").unwrap_or_else(|| REDACTED.to_owned()),
        text("code").unwrap_or_default(),
        text("location").unwrap_or_default(),
    ]
}

/// `safe` is a log line that already passed both redaction passes. Fields not
/// named here (ids, spans, anything added later) never enter the event.
pub(super) fn build(safe: &Value, origin: &Origin, fingerprint: [String; 3]) -> Event<'static> {
    let text = |key: &str| safe.get(key).and_then(printable);
    // An error inside a request names its route only on the span: the closed
    // template and method are taken from it, nothing else of the span.
    let of_request = |key: &str| {
        text(key).or_else(|| {
            safe.get("span")
                .and_then(|span| span.get(key))
                .and_then(printable)
        })
    };
    // The code of a `code:/schema/path` error; the path stays on the host.
    let error_code = text("error").and_then(|error| error.split(':').next().map(ToOwned::to_owned));
    let tags = [
        ("service", Some(origin.service.to_owned())),
        ("code", text("code")),
        ("location", text("location")),
        ("error_code", error_code),
        ("sqlstate", text("sqlstate")),
        ("route", of_request("route")),
        ("method", of_request("method")),
        ("status", text("status")),
    ]
    .into_iter()
    .filter_map(|(key, value)| value.map(|value| (key.to_owned(), value)))
    .collect();
    let [message, ..] = &fingerprint;
    Event {
        level: Level::Error,
        logger: text("target"),
        message: Some(message.clone()),
        platform: Cow::Borrowed("native"),
        release: Some(Cow::Owned(origin.release.clone())),
        environment: Some(Cow::Borrowed(origin.environment)),
        fingerprint: Cow::Owned(fingerprint.into_iter().map(Cow::Owned).collect()),
        tags,
        ..Event::default()
    }
}

/// Strings and numbers only; a redacted value is left out.
fn printable(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if text != REDACTED => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}
