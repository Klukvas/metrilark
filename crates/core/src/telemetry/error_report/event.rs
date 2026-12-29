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

pub(super) struct Report {
    pub event: Event<'static>,
    /// Message, code and location: the grouping and the rate cap key.
    pub fingerprint: [String; 3],
}

/// `safe` is a log line that already passed both redaction passes. Fields not
/// named here (ids, spans, anything added later) never enter the event.
pub(super) fn build(safe: &Value, origin: &Origin) -> Report {
    let text = |key: &str| safe.get(key).and_then(printable);
    let message = text("message").unwrap_or_else(|| REDACTED.to_owned());
    let code = text("code");
    let location = text("location");
    let fingerprint = [
        message.clone(),
        code.clone().unwrap_or_default(),
        location.clone().unwrap_or_default(),
    ];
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
        ("code", code),
        ("location", location),
        ("error_code", error_code),
        ("sqlstate", text("sqlstate")),
        ("route", of_request("route")),
        ("method", of_request("method")),
        ("status", text("status")),
    ]
    .into_iter()
    .filter_map(|(key, value)| value.map(|value| (key.to_owned(), value)))
    .collect();
    let event = Event {
        level: Level::Error,
        logger: text("target"),
        message: Some(message),
        platform: Cow::Borrowed("native"),
        release: Some(Cow::Owned(origin.release.clone())),
        environment: Some(Cow::Borrowed(origin.environment)),
        fingerprint: Cow::Owned(fingerprint.iter().cloned().map(Cow::Owned).collect()),
        tags,
        ..Event::default()
    };
    Report { event, fingerprint }
}

/// Strings and numbers only; a redacted value is left out.
fn printable(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if text != REDACTED => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}
