//! Log redaction (privacy.md, «Логи и трассировка»).
//!
//! Two rules apply to every JSON log line before it reaches stdout:
//!
//! 1. **Field allowlist.** Only keys in [`ALLOWED`] survive, and only with
//!    the shape their key allows. Free-shape strings also go through the
//!    secret patterns; strict shapes cannot hold one ([`strict_shape`]). Any
//!    other key keeps only a
//!    boolean or null; strings, numbers (user and visitor ids are numbers
//!    too), objects and arrays become `[redacted]`. Keys the formatter itself
//!    writes ([`FORMATTER`]) are kept as is only when the value has the shape
//!    the formatter produces; otherwise they count as unknown, so an event
//!    field cannot hide behind them.
//! 2. **Secret patterns.** Backend keys, diagnostic and read tokens, the `dt`
//!    parameter, the `mlk_diag` fragment, query strings and fragments of URLs
//!    and paths, sensitive headers, the session cookie, e-mail addresses and
//!    IP addresses become `[redacted]` wherever they appear. Over-redaction is
//!    accepted: a sensitive header name takes the rest of its line with it.
//!
//! Patterns cannot recognise an opaque value out of context (an invite token
//! from a request body, a session id on its own). Such values are held in
//! `SecretString` or a type with a redacting `Debug`, so they never reach a
//! log as text. The public project id (`mlk_…_pk_…`) is not a secret and
//! stays readable.

use std::borrow::Cow;
use std::sync::LazyLock;

use super::{catalog, routes::RouteReader};
use regex::Regex;
use serde_json::{Map, Value};
use std::net::{IpAddr, SocketAddr};

pub const REDACTED: &str = "[redacted]";
// Match one encoding pass: each prefix byte may be raw or percent-encoded.
// Encoded uppercase ASCII has a different byte value (M=%4d, m=%6d),
// whereas regex case folding only handles the raw letter and hex digits.
fn encoded_prefix_literal(text: &str) -> String {
    text.bytes()
        .map(|byte| {
            let raw = regex::escape(&char::from(byte).to_string());
            if byte.is_ascii_lowercase() {
                format!("(?:{raw}|%{byte:02x}|%{:02x})", byte.to_ascii_uppercase())
            } else {
                format!("(?:{raw}|%{byte:02x})")
            }
        })
        .collect()
}
static SECRET_TOKEN_PATTERN: LazyLock<String> = LazyLock::new(|| {
    format!(
        "(?i){}(?:(?:{}|{}){}(?:{}|{})|{}){}[0-9a-z_%-]*",
        encoded_prefix_literal("mlk_"),
        encoded_prefix_literal("prod"),
        encoded_prefix_literal("stg"),
        encoded_prefix_literal("_"),
        encoded_prefix_literal("sk"),
        encoded_prefix_literal("dt"),
        encoded_prefix_literal("rt"),
        encoded_prefix_literal("_"),
    )
});
static SECRET_TOKEN: LazyLock<Regex> = LazyLock::new(|| compile(&SECRET_TOKEN_PATTERN));

pub(crate) fn contains_secret_token(text: &str) -> bool {
    SECRET_TOKEN.is_match(text)
}

/// Keys an event or span may carry. Adding a key here is a privacy
/// decision; the value must still have its key's shape (see [`safe_field`]).
pub const ALLOWED: &[&str] = &[
    // privacy.md allowlist.
    "request_id",
    "event_id",
    "project_id",
    "environment_id",
    "source_class",
    "code",
    "size_bytes",
    "duration_ms",
    // HTTP spans: the route template (`MatchedPath`), never the URI, and the
    // method from a closed list.
    "route",
    "method",
    "status",
    "latency",
    // Process life cycle.
    "service",
    "version",
    "sqlstate",
    "dropped_routes",
    "listener",
    "dependency",
    "timeout_ms",
    "location",
    "build",
    // Message: a catalog literal. Error, panic, reason: closed shapes, with
    // every secret pattern replaced.
    "message",
    "error",
    "panic",
    "reason",
    // `metrilark journal-guard` (4-08 S5): closed codes, WAL positions and
    // numbers of its own state, never event data, SQL or driver text.
    "guard_cause",
    "guard_decision",
    "guard_value",
    "guard_role",
    "guard_step",
    "guard_signal",
    "guard_from_lsn",
    "guard_to_lsn",
    "guard_caught_up_lsn",
    "guard_pid",
    "guard_rows",
    "guard_tick_ms",
    "guard_entry_ms",
    "guard_syncrep_entry_ms",
    "guard_return_streak_ms",
    "guard_return_spacing_ms",
    "guard_reaper_xact_ms",
    "guard_sampler_xact_ms",
    // Journal tasks of ingest and worker (4-08 S6): the budget sampler, the
    // maintenance runtime and the journal cleanup. Closed codes and numbers
    // of the task's own state, never event data, SQL or driver text. The
    // booleans `sampler_drained` and `cleanup_replay` need no entry: an
    // unknown key keeps a boolean.
    "sampler_cycle_ms",
    "sampler_key_refresh_ms",
    "sampler_closed_key_ms",
    "sampler_audit_ms",
    "sampler_cycle_rows",
    "sampler_cycle_bytes",
    "sampler_skipped",
    "sampler_reported",
    "sampler_organizations",
    "sampler_cycles",
    "sampler_permille",
    "sampler_step",
    "sampler_direction",
    "sampler_source",
    "sampler_kind",
    "sampler_signal",
    "sampler_invariant",
    "journal_runtime_task",
    "journal_runtime_step",
    "journal_runtime_seconds",
    "cleanup_age_seconds",
    "cleanup_hour_us",
    // The deletion runner in `worker` (stage 5, P2): the internal job id, its
    // kind and its failed attempts. No names, visitor or account data.
    "deletion_job_id",
    "deletion_kind",
    "deletion_attempts",
];

/// `deletion_job.kind`: the only values `deletion_kind` keeps.
const DELETION_KINDS: &[&str] = &["organization", "project", "property_keys"];

/// Keys whose value is only ever a number.
const NUMBERS: &[&str] = &[
    "status",
    "size_bytes",
    "duration_ms",
    "timeout_ms",
    "latency",
    "guard_pid",
    "guard_rows",
    "guard_tick_ms",
    "guard_entry_ms",
    "guard_syncrep_entry_ms",
    "guard_return_streak_ms",
    "guard_return_spacing_ms",
    "guard_reaper_xact_ms",
    "guard_sampler_xact_ms",
    "sampler_cycle_ms",
    "sampler_key_refresh_ms",
    "sampler_closed_key_ms",
    "sampler_audit_ms",
    "sampler_cycle_rows",
    "sampler_cycle_bytes",
    "sampler_skipped",
    "sampler_reported",
    "sampler_organizations",
    "sampler_cycles",
    "sampler_permille",
    "journal_runtime_seconds",
    "cleanup_age_seconds",
    "cleanup_hour_us",
    "deletion_attempts",
];

/// A WAL position as PostgreSQL prints `pg_lsn`: `X/Y`, uppercase hex.
const LSN_KEYS: &[&str] = &["guard_from_lsn", "guard_to_lsn", "guard_caught_up_lsn"];

/// Keys the formatter writes, with the shape of the value it writes. A value
/// of another shape (an event field that reuses the key) counts as unknown.
pub const FORMATTER: &[(&str, &str)] = &[
    (
        "timestamp",
        r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,9})?Z$",
    ),
    ("level", r"^(?:TRACE|DEBUG|INFO|WARN|ERROR)$"),
    (
        "target",
        r"^[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*$",
    ),
    // The address a listener bound, logged once by `bind`: loopback, private
    // or unspecified. A public address under this key is someone's peer.
    (
        "local_addr",
        r"^(?:127(?:\.\d{1,3}){3}|10(?:\.\d{1,3}){3}|192\.168(?:\.\d{1,3}){2}|172\.(?:1[6-9]|2\d|3[01])(?:\.\d{1,3}){2}|0\.0\.0\.0|\[::1?\]):\d{1,5}$",
    ),
];

/// The span name, honoured only inside `span`/`spans`: at event level the
/// key is an ordinary field and could hold a slug or a user name.
// Lowercase words, optional embedded digits, single underscores between words.
const SPAN_NAME: (&str, &str) = ("name", r"^[a-z][a-z0-9]*(?:_[a-z][a-z0-9]*)*$");

static FORMATTER_SHAPES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    FORMATTER
        .iter()
        .map(|(key, shape)| (*key, compile(shape)))
        .collect()
});

static SPAN_NAME_SHAPE: LazyLock<Regex> = LazyLock::new(|| compile(SPAN_NAME.1));

fn compile(pattern: &str) -> Regex {
    // Patterns are constants covered by tests: a typo fails every test run,
    // never production.
    Regex::new(pattern).unwrap_or_else(|error| panic!("redaction pattern: {error}"))
}

mod text;

/// Replaces sensitive intervals over one common pre-sanitized text view.
pub fn redact_text(text: &str) -> Cow<'_, str> {
    self::text::redact(text, false)
}

/// For diagnostics printed before logging exists (configuration errors):
/// quoted values may be anything a user typed, so they go too.
pub fn redact_diagnostic(text: &str) -> String {
    self::text::redact(text, true).into_owned()
}

/// Applies the field allowlist and the secret patterns to one JSON log line.
///
/// A line that is not a JSON object is replaced whole: without its keys
/// there is no way to tell a safe value from user input.
pub fn redact_json_line(line: &str) -> String {
    redact_json_value(line, &RouteReader::default()).to_string()
}

/// The redacted line as a value, so the Pretty writer formats it without
/// parsing the serialised line a second time.
pub(crate) fn redact_json_value(line: &str, routes: &RouteReader) -> Value {
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(fields)) => {
            Value::Object(redact_fields(fields, FieldContext::Root, routes))
        }
        _ => serde_json::json!({
            "level": "ERROR",
            "message": "log line dropped: not a JSON object",
        }),
    }
}

// These contexts validate formatter structure, not authenticity of JSON.
// SafeVisitor owns native metadata provenance before serialization.
#[derive(Clone, Copy)]
enum FieldContext {
    Root,
    Fields,
    Span,
}

fn metadata_shape(context: FieldContext, key: &str, text: &str) -> bool {
    match context {
        FieldContext::Root => has_formatter_shape(key, text, false),
        FieldContext::Span if key == "name" => has_formatter_shape(key, text, true),
        _ => false,
    }
}

fn redact_fields(
    fields: Map<String, Value>,
    context: FieldContext,
    routes: &RouteReader,
) -> Map<String, Value> {
    fields
        .into_iter()
        .map(|(key, value)| {
            let value = match (context, key.as_str(), value) {
                (FieldContext::Root, "fields", Value::Object(fields)) => {
                    Value::Object(redact_fields(fields, FieldContext::Fields, routes))
                }
                (FieldContext::Root, "span", Value::Object(fields)) => {
                    Value::Object(redact_fields(fields, FieldContext::Span, routes))
                }
                (FieldContext::Root, "spans", Value::Array(items)) => Value::Array(
                    items
                        .into_iter()
                        .map(|item| match item {
                            Value::Object(fields) => {
                                Value::Object(redact_fields(fields, FieldContext::Span, routes))
                            }
                            _ => Value::String(REDACTED.to_owned()),
                        })
                        .collect(),
                ),
                (FieldContext::Root, "fields" | "span" | "spans", Value::Null) => Value::Null,
                (FieldContext::Root, "fields" | "span" | "spans", _) => {
                    Value::String(REDACTED.to_owned())
                }
                (_, _, Value::String(text)) if metadata_shape(context, &key, &text) => {
                    Value::String(text)
                }
                (_, _, value) => safe_field(&key, value, routes),
            };
            (key, value)
        })
        .collect()
}

// The pinned formatter emits a four-digit Gregorian UTC date/time and at
// most nanosecond precision. Parse only this bounded ASCII shape, no offsets
// or leap-second notation that SystemTime never produces.
fn utc_timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    if !(20..=30).contains(&bytes.len()) || !text.is_ascii() || bytes.last() != Some(&b'Z') {
        return false;
    }
    for (index, expected) in [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')] {
        if bytes[index] != expected {
            return false;
        }
    }
    let components = [(0, 4), (5, 7), (8, 10), (11, 13), (14, 16), (17, 19)];
    if !components
        .iter()
        .all(|&(start, end)| bytes[start..end].iter().all(u8::is_ascii_digit))
    {
        return false;
    }
    if bytes.len() != 20
        && (bytes[19] != b'.'
            || bytes.len() < 22
            || !bytes[20..bytes.len() - 1].iter().all(u8::is_ascii_digit))
    {
        return false;
    }
    let number = |start: usize, end: usize| {
        bytes[start..end]
            .iter()
            .fold(0u32, |value, byte| value * 10 + u32::from(byte - b'0'))
    };
    let (year, month, day) = (number(0, 4), number(5, 7), number(8, 10));
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day) && number(11, 13) < 24 && number(14, 16) < 60 && number(17, 19) < 60
}

pub(crate) fn has_formatter_shape(key: &str, text: &str, span: bool) -> bool {
    // Trusted formatter shapes do not exempt backend/diagnostic token patterns.
    if contains_secret_token(text) {
        return false;
    }
    if key == "timestamp" {
        return utc_timestamp(text);
    }
    if key == "local_addr" {
        return private_listener(text);
    }
    if span && key == SPAN_NAME.0 {
        return SPAN_NAME_SHAPE.is_match(text);
    }
    FORMATTER_SHAPES
        .iter()
        .any(|(name, shape)| *name == key && shape.is_match(text))
}

pub fn private_listener(text: &str) -> bool {
    let Ok(addr) = text.parse::<SocketAddr>() else {
        return false;
    };
    match addr.ip() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_unspecified(),
        IpAddr::V6(ip) => {
            ip.is_loopback() || ip.is_unspecified() || (ip.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

fn lsn(text: &str) -> bool {
    let hex = |part: &str| {
        (1..=8).contains(&part.len())
            && part
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
    };
    text.split_once('/')
        .is_some_and(|(high, low)| hex(high) && hex(low))
}

pub fn uuid(text: &str, lowercase: bool) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit() && (!lowercase || !b.is_ascii_uppercase())
            }
        })
}

static ENUM: LazyLock<Regex> = LazyLock::new(|| compile(r"^[a-z0-9_.-]{1,64}$"));
static ERROR: LazyLock<Regex> =
    LazyLock::new(|| compile(r"^[a-z0-9_.]{1,64}(:/[A-Za-z0-9_/\[\]]{0,200})?$"));
static LOCATION: LazyLock<Regex> = LazyLock::new(|| compile(r"^[A-Za-z0-9_.-]+\.rs:[0-9]+$"));
/// A PostgreSQL setting name as `SHOW` spells it (`TimeZone`, `lock_timeout`).
static SETTING: LazyLock<Regex> = LazyLock::new(|| compile(r"^[A-Za-z][A-Za-z_]{0,63}$"));
static TYPE_ID: LazyLock<Regex> = LazyLock::new(|| compile(r"^prj_[0-7][0-9a-hjkmnp-tv-z]{25}$"));

/// Keys whose accepted shape can never contain a text-redaction match, so the
/// scan is skipped. A UUID, a type id and a fixed word have none of `:`, `.`,
/// `@`, `%`, `/`, `#`, `=`, `,`, `(`, `\`, whitespace or `l`, one of which
/// every text rule needs. Catalog messages are not safe by alphabet (one has
/// a `:`): they are exact literals, and `privacy_tests::strict_shapes` checks
/// that the scan leaves each one unchanged. A WAL position has one `/`
/// between two runs of uppercase hex; the same test checks its extremes.
/// `None`: no strict shape.
pub(crate) fn strict_shape(key: &str, text: &str) -> Option<bool> {
    match key {
        "request_id" => Some(uuid(text, false)),
        "event_id" => Some(uuid(text, true)),
        "project_id" => Some(uuid(text, false) || TYPE_ID.is_match(text)),
        "environment_id" => Some(uuid(text, false) || ["production", "staging"].contains(&text)),
        "message" => Some(catalog::approved(text)),
        "guard_signal" => Some(["SIGTERM", "SIGINT"].contains(&text)),
        "deletion_job_id" => Some(uuid(text, false)),
        "deletion_kind" => Some(DELETION_KINDS.contains(&text)),
        key if LSN_KEYS.contains(&key) => Some(lsn(text)),
        "sqlstate" => Some(
            text.len() == 5
                && text
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase()),
        ),
        _ => None,
    }
}

/// The field name selects a shape. No string gets accepted just because its
/// name is allowlisted. Values of a free shape also get the text scan as
/// defence in depth; strict shapes ([`strict_shape`]) cannot need it.
pub(crate) fn safe_field(key: &str, value: Value, routes: &RouteReader) -> Value {
    let rejected = || Value::String(REDACTED.to_owned());
    if key == "route" {
        return Value::String(
            value
                .as_str()
                .map_or(super::routes::UNMATCHED, |text| routes.resolve(text))
                .to_owned(),
        );
    }
    if key == "method" {
        let method = value
            .as_str()
            .filter(|method| {
                [
                    "GET", "HEAD", "POST", "PUT", "DELETE", "CONNECT", "OPTIONS", "TRACE", "PATCH",
                ]
                .contains(method)
            })
            .unwrap_or("OTHER");
        return Value::String(method.to_owned());
    }
    if !ALLOWED.contains(&key) {
        return match value {
            Value::Null | Value::Bool(_) => value,
            _ => rejected(),
        };
    }
    if key == "version" && value.as_i64().is_some() {
        return value;
    }
    if key == "dropped_routes" {
        return if value.as_u64().is_some() {
            value
        } else {
            rejected()
        };
    }
    if NUMBERS.contains(&key) {
        return if value.is_number() { value } else { rejected() };
    }
    let Value::String(text) = value else {
        return rejected();
    };
    if text == REDACTED {
        return Value::String(text);
    }
    if let Some(valid) = strict_shape(key, &text) {
        return if valid {
            Value::String(text)
        } else {
            rejected()
        };
    }
    let valid = match key {
        "error" => ERROR.is_match(&text),
        "location" => LOCATION.is_match(&text),
        "sampler_invariant" => SETTING.is_match(&text),
        "panic" => false,
        "build" => {
            #[cfg(feature = "test-hooks")]
            if text == crate::test_hooks::marker() {
                return Value::String(text);
            }
            #[cfg(feature = "fake-providers")]
            if text == crate::fake_providers::marker() {
                return Value::String(text);
            }
            ENUM.is_match(&text)
        }
        _ => ENUM.is_match(&text),
    };
    if valid {
        Value::String(redact_text(&text).into_owned())
    } else {
        rejected()
    }
}

#[cfg(test)]
mod tests {
    use super::super::samples::SECRETS;
    use super::*;
    use serde_json::json;

    fn redacted_line(line: &Value) -> Value {
        serde_json::from_str(&redact_json_line(&line.to_string())).expect("json")
    }

    #[test]
    fn deletion_runner_fields_keep_only_their_shapes() {
        let job = "0b9f6c2e-8d1a-4c3b-9e7f-1a2b3c4d5e6f";
        let kept = redacted_line(&json!({
            "deletion_job_id": job,
            "deletion_kind": "property_keys",
            "deletion_attempts": 6,
        }));
        assert_eq!(kept["deletion_job_id"], job);
        assert_eq!(kept["deletion_kind"], "property_keys");
        assert_eq!(kept["deletion_attempts"], 6);
        for (key, value) in [
            ("deletion_job_id", json!("job-42")),
            ("deletion_job_id", json!(42)),
            ("deletion_kind", json!("Acme Corp organization")),
            ("deletion_kind", json!("user")),
            ("deletion_attempts", json!("6")),
        ] {
            let blanked = redacted_line(&json!({ key: value }));
            assert_eq!(blanked[key], REDACTED, "{key}={value}");
        }
    }

    #[test]
    fn every_secret_kind_is_redacted_in_text() {
        for (kind, text, secret) in SECRETS {
            let redacted = redact_text(text);
            assert!(!redacted.contains(secret), "{kind}: {redacted}");
            assert!(redacted.contains(REDACTED), "{kind}: {redacted}");
        }
    }

    #[test]
    fn readable_text_stays_readable() {
        for text in [
            "pid mlk_prod_pk_01jd8x at metrilark_core::config::Settings 12:30:45",
            "serde::de::Error in crate::db::connect",
            "f64::from(x) via std::f64::consts",
            "retry@3 with metrics@0.24.6 on abc@main",
            "route /v1/events answered 404",
            "GET /v1/events",
        ] {
            assert_eq!(redact_text(text), text);
        }
    }

    #[test]
    fn unknown_fields_keep_only_booleans() {
        let out = redacted_line(&json!({
            "message": "done",
            "url": "/pricing?utm=x",
            "user_agent": "Mozilla/5.0",
            "body": { "props": 1 },
            "user_id": 123_456_789,
            "size_bytes": 512,
            "ok": true,
        }));
        for key in ["url", "user_agent", "body", "user_id"] {
            assert_eq!(out[key], REDACTED, "{key}");
        }
        assert_eq!(out["size_bytes"], 512);
        assert_eq!(out["ok"], true);
        assert_eq!(out["message"], REDACTED);
    }

    #[test]
    fn allowed_fields_are_scanned_too() {
        let out = redacted_line(&json!({
            "code": "user@example.com",
            "status": "203.0.113.42",
            "location": "mlk_prod_sk_abc",
            "listener": "public",
            "span": { "name": "http_request", "route": "/p/{id}", "request_id": "0b9f-11" },
        }));
        assert_eq!(out["code"], REDACTED);
        assert_eq!(out["status"], REDACTED);
        assert_eq!(out["location"], REDACTED);
        assert_eq!(out["listener"], "public");
        assert_eq!(out["span"]["route"], "[unmatched]");
        assert_eq!(out["span"]["request_id"], REDACTED);
    }

    #[test]
    fn formatter_keys_pass_only_with_the_formatter_shape() {
        let kept = redacted_line(&json!({
            "timestamp": "2026-11-12T11:06:16.672235Z",
            "level": "INFO",
            "target": "metrilark_core::telemetry",
            "local_addr": "127.0.0.1:8080",
            "span": { "name": "http_request" },
        }));
        assert_eq!(kept["local_addr"], "127.0.0.1:8080");
        assert_eq!(kept["target"], "metrilark_core::telemetry");
        assert_eq!(kept["span"]["name"], "http_request");

        let reused = redacted_line(&json!({
            "timestamp": "from 203.0.113.42",
            "name": "acme",
            "local_addr": "203.0.113.42:5000",
            "target": "acme project",
        }));
        for key in ["timestamp", "name", "local_addr", "target"] {
            assert_eq!(reused[key], REDACTED, "{key}");
        }
    }

    #[test]
    fn nested_span_fields_follow_the_same_rules() {
        let out = redacted_line(&json!({
            "spans": [{ "name": "http_request", "uri": "/r?q=1", "method": "GET mlk_prod_sk_abc" }],
        }));
        assert_eq!(out["spans"][0]["uri"], REDACTED);
        assert_eq!(out["spans"][0]["method"], "OTHER");
    }

    #[test]
    fn scanned_fields_keep_text_around_secrets() {
        let out = redacted_line(&json!({ "error": "connect to 10.0.0.5 failed: timeout" }));
        assert_eq!(out["error"], REDACTED);
    }

    #[test]
    fn diagnostics_lose_quoted_values_and_keep_key_names() {
        let text = "invalid type: string \"hunter2secret\", expected u16 for key `api.listen_addr`";
        let out = redact_diagnostic(text);
        assert!(!out.contains("hunter2secret"), "{out}");
        assert!(out.contains("`api.listen_addr`"), "{out}");
    }

    #[test]
    fn a_line_that_is_not_a_json_object_is_dropped() {
        for line in ["plain text 203.0.113.42", "[1,2]", "\"string\""] {
            let out = redact_json_line(line);
            assert!(!out.contains("203.0.113.42"));
            assert!(out.contains("log line dropped"), "{out}");
        }
    }
}
