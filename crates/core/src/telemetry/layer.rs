//! Record values once into a safe scalar event, before any formatter sees them.

use std::fmt::{self, Write as _};
use std::io::Write as _;

use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Subscriber};
use tracing_log::NormalizeEvent;
use tracing_subscriber::fmt::{
    MakeWriter,
    format::Writer,
    time::{FormatTime, SystemTime},
};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use super::error_report::ErrorReporter;
use super::redact::{self, REDACTED};
use super::routes::RouteReader;

pub const FOREIGN_ROOTS: &[&str] = &[
    "sqlx",
    "hyper",
    "h2",
    "tower_http",
    "reqwest",
    "rustls",
    "lettre",
];

fn own(target: &str) -> bool {
    target
        .split("::")
        .next()
        .is_some_and(|root| root.starts_with("metrilark_") && root.len() > "metrilark_".len())
}

fn accepted_target(target: &str) -> bool {
    redact::has_formatter_shape("target", target, false)
        && (own(target) || FOREIGN_ROOTS.contains(&target.split("::").next().unwrap_or_default()))
}

// Dynamic bridge targets are data even when every segment looks like Rust.
// At each segment boundary inspect only bounded address candidates, before
// the generic text scanner's deliberate native-module exception.
fn bridge_target_contains_ip(target: &str) -> bool {
    target.match_indices("::").any(|(start, _)| {
        let suffix = &target[start + 2..];
        let Some(window) = suffix.get(..suffix.len().min(45)) else {
            return false;
        };
        window
            .match_indices("::")
            .map(|(end, _)| &window[..end])
            .chain((suffix.len() <= 45).then_some(suffix))
            .any(|candidate| candidate.parse::<std::net::IpAddr>().is_ok())
    })
}

#[derive(Debug)]
pub(super) struct SafeLayer<M> {
    pub writer: M,
    pub routes: RouteReader,
    pub reporter: Option<ErrorReporter>,
}

#[derive(Debug, Clone)]
struct SafeSpan(Map<String, Value>);

impl<S, M> Layer<S> for SafeLayer<M>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    M: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        if !own(attrs.metadata().target()) {
            return;
        }
        let mut visitor = SafeVisitor::new(&self.routes, false);
        attrs.record(&mut visitor);
        let name = attrs.metadata().name();
        visitor.fields.insert(
            "name".to_owned(),
            Value::String(
                if redact::has_formatter_shape("name", name, true) {
                    name
                } else {
                    REDACTED
                }
                .to_owned(),
            ),
        );
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(SafeSpan(visitor.fields));
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else {
            return;
        };
        if !own(span.metadata().target()) {
            return;
        }
        let mut visitor = SafeVisitor::new(&self.routes, false);
        values.record(&mut visitor);
        if let Some(stored) = span.extensions_mut().get_mut::<SafeSpan>() {
            stored.0.extend(visitor.fields);
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        // is_log compares the genuine LogTracer callsite, never a user field.
        let bridge = event.is_log();
        let normalized = if bridge {
            event.normalized_metadata()
        } else {
            None
        };
        let metadata = normalized.as_ref().unwrap_or_else(|| event.metadata());
        let target = metadata.target();
        if !accepted_target(target) {
            return;
        }
        // Token patterns apply to both origins. Only dynamic bridge targets
        // need the broader text scan; native Rust paths such as face::add stay.
        if redact::contains_secret_token(target)
            || (bridge
                && (bridge_target_contains_ip(target)
                    || redact::redact_text(target).as_ref() != target))
        {
            return;
        }
        let metadata_only = bridge || !own(target);
        if metadata_only && *metadata.level() > Level::WARN {
            return;
        }
        let mut fields = if metadata_only {
            Map::new()
        } else {
            let mut visitor = SafeVisitor::new(&self.routes, true);
            event.record(&mut visitor);
            if let Some(scope) = ctx.event_scope(event) {
                let spans: Vec<_> = scope
                    .from_root()
                    .filter_map(|span| {
                        span.extensions()
                            .get::<SafeSpan>()
                            .map(|safe| Value::Object(safe.0.clone()))
                    })
                    .collect();
                if let Some(current) = spans.last() {
                    visitor.fields.insert("span".to_owned(), current.clone());
                }
                if !spans.is_empty() {
                    visitor
                        .fields
                        .insert("spans".to_owned(), Value::Array(spans));
                }
            }
            let mut timestamp = String::new();
            if SystemTime
                .format_time(&mut Writer::new(&mut timestamp))
                .is_ok()
            {
                visitor
                    .fields
                    .insert("timestamp".to_owned(), Value::String(timestamp));
            }
            visitor.fields
        };
        fields.insert(
            "level".to_owned(),
            Value::String(metadata.level().to_string()),
        );
        fields.insert("target".to_owned(), Value::String(target.to_owned()));
        if let Ok(line) = serde_json::to_string(&fields) {
            {
                let mut writer = self.writer.make_writer();
                let _ = writeln!(writer, "{line}");
            }
            // Only our own errors leave the host, and only after the same
            // second redaction pass stdout gets (ADR-0012).
            if let Some(reporter) = &self.reporter
                && !metadata_only
                && *metadata.level() == Level::ERROR
            {
                reporter.report(&redact::redact_json_value(&line, &self.routes));
            }
        }
    }
}

struct SafeVisitor<'a> {
    fields: Map<String, Value>,
    routes: &'a RouteReader,
    is_event: bool,
}

impl<'a> SafeVisitor<'a> {
    fn new(routes: &'a RouteReader, is_event: bool) -> Self {
        Self {
            fields: Map::new(),
            routes,
            is_event,
        }
    }

    fn insert(&mut self, field: &Field, value: Value) {
        // Metadata and containers have trusted origins, never event values.
        if [
            "level",
            "target",
            "timestamp",
            "name",
            "fields",
            "span",
            "spans",
        ]
        .contains(&field.name())
        {
            return;
        }
        // Only event formatter context may carry a validated listener. Span
        // creation/record and ordinary fields cannot borrow that exception.
        let value = if self.is_event
            && field.name() == "local_addr"
            && value.as_str().is_some_and(redact::private_listener)
        {
            value
        } else {
            redact::safe_field(field.name(), value, self.routes)
        };
        self.fields.insert(field.name().to_owned(), value);
    }
}

/// Only the message field may be formatted; production messages are static
/// implicit literals enforced by the syn check. Stop allocating
/// at 800 bytes (the most 200 Unicode scalar values can occupy).
#[derive(Default)]
struct Bounded {
    text: String,
    overflow: bool,
}
impl fmt::Write for Bounded {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if self.text.len().saturating_add(text.len()) > 800 {
            self.overflow = true;
            return Err(fmt::Error);
        }
        self.text.push_str(text);
        Ok(())
    }
}

impl Visit for SafeVisitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.insert(field, Value::String(value.to_owned()));
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.insert(field, Value::Bool(value));
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.insert(field, value.into());
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.insert(field, value.into());
    }
    fn record_i128(&mut self, field: &Field, value: i128) {
        self.insert(
            field,
            serde_json::Number::from_i128(value)
                .map_or(Value::String(REDACTED.to_owned()), Value::Number),
        );
    }
    fn record_u128(&mut self, field: &Field, value: u128) {
        self.insert(
            field,
            serde_json::Number::from_u128(value)
                .map_or(Value::String(REDACTED.to_owned()), Value::Number),
        );
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.insert(
            field,
            serde_json::Number::from_f64(value)
                .map_or(Value::String(REDACTED.to_owned()), Value::Number),
        );
    }
    fn record_error(&mut self, field: &Field, _: &(dyn std::error::Error + 'static)) {
        self.insert(field, Value::String(REDACTED.to_owned()));
    }
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() != "message" || !self.is_event {
            self.insert(field, Value::String(REDACTED.to_owned()));
            return;
        }
        let mut bounded = Bounded::default();
        let valid = write!(&mut bounded, "{value:?}").is_ok() && !bounded.overflow;
        self.insert(
            field,
            Value::String(if valid {
                bounded.text
            } else {
                REDACTED.to_owned()
            }),
        );
    }
}
