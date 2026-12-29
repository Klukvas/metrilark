//! Structured logging. JSON lines to stdout by default (ADR-0009); `pretty`
//! is for a developer terminal only. Every line passes the redaction layer
//! ([`redact`]) on its way out, and panics are logged through the same path.

#[cfg(test)]
mod canary;
pub mod catalog;
pub mod error;
mod error_report;
mod layer;
mod panic;
#[cfg(test)]
mod privacy_tests;
pub mod redact;
pub mod routes;
#[cfg(test)]
mod samples;
#[cfg(test)]
mod throughput;
pub mod writer;

use serde::Deserialize;
use thiserror::Error;
use tracing::Subscriber;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

use self::writer::{Mode, RedactingMakeWriter};

pub use error_report::{Delivery, ErrorReporter, FlushOnDrop};

const DEFAULT_FILTER: &str = "info";
const FILTER_ENV: &str = "RUST_LOG";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    Json,
    Pretty,
}

#[derive(Debug, Error)]
pub enum TelemetryError {
    /// A typo in `RUST_LOG` must not silently fall back to another level.
    #[error("{FILTER_ENV}: {0}")]
    InvalidFilter(String),
    #[error("cannot install the log subscriber: {0}")]
    Init(#[from] tracing_subscriber::util::TryInitError),
}

const LEVELS: [&str; 6] = ["trace", "debug", "info", "warn", "error", "off"];

/// The level filter: `RUST_LOG` when set, `info` when unset or empty.
///
/// `EnvFilter` reads a bare word as a target name, so `RUST_LOG=inf` would
/// switch every log off without an error. A directive without `=` must
/// therefore be a level; targets are written `target=level`.
pub fn filter_from(value: Option<&str>) -> Result<EnvFilter, TelemetryError> {
    let directives = value.map(str::trim).filter(|value| !value.is_empty());
    // EnvFilter's field matchers format Debug before a Layer can sanitise it.
    // Metadata-only directives retain level/target/span-name filtering.
    if directives.is_some_and(|text| {
        text.split('{').skip(1).any(|fields| {
            fields
                .split('}')
                .next()
                .is_some_and(|fields| fields.contains('='))
        })
    }) {
        return Err(TelemetryError::InvalidFilter(
            "field-value directives are unsupported; use target=level".to_owned(),
        ));
    }
    let Some(directives) = directives else {
        return Ok(EnvFilter::new(DEFAULT_FILTER));
    };
    if let Some(bare) = directives
        .split(',')
        .map(str::trim)
        .find(|directive| !directive.contains(['=', '[']) && !is_level(directive))
    {
        return Err(TelemetryError::InvalidFilter(format!(
            "`{bare}` is not a level ({}); write `target=level` for a target",
            LEVELS.join(", ")
        )));
    }
    EnvFilter::builder()
        .parse(directives)
        .map_err(|error| TelemetryError::InvalidFilter(error.to_string()))
}

fn is_level(word: &str) -> bool {
    LEVELS.iter().any(|level| level.eq_ignore_ascii_case(word))
}

/// The subscriber every binary installs: level filter, the chosen format and
/// the redacting writer in front of `writer`. Tests pass a capturing writer to
/// check exactly what production would print.
pub fn subscriber<M>(
    format: LogFormat,
    directives: Option<&str>,
    writer: M,
) -> Result<Box<dyn Subscriber + Send + Sync>, TelemetryError>
where
    M: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    subscriber_with_routes(format, directives, writer, routes::RouteReader::default())
}

/// Installs a private route snapshot in this subscriber, independent of globals.
pub fn subscriber_with_routes<M>(
    format: LogFormat,
    directives: Option<&str>,
    writer: M,
    routes: routes::RouteReader,
) -> Result<Box<dyn Subscriber + Send + Sync>, TelemetryError>
where
    M: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    build_subscriber(format, directives, writer, routes, None)
}

fn build_subscriber<M>(
    format: LogFormat,
    directives: Option<&str>,
    writer: M,
    routes: routes::RouteReader,
    reporter: Option<ErrorReporter>,
) -> Result<Box<dyn Subscriber + Send + Sync>, TelemetryError>
where
    M: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    use tracing_subscriber::layer::SubscriberExt;
    let mode = match format {
        LogFormat::Json => Mode::Json,
        LogFormat::Pretty => Mode::Pretty,
    };
    Ok(Box::new(
        tracing_subscriber::registry()
            .with(filter_from(directives)?)
            .with(layer::SafeLayer {
                writer: RedactingMakeWriter::with_routes(writer, mode, routes.clone()),
                routes,
                reporter,
            }),
    ))
}

/// Installs the global subscriber and the panic hook. Call once, first thing
/// in `main`.
pub fn init(format: LogFormat) -> Result<(), TelemetryError> {
    init_with_reporter(format, None)
}

/// [`init`] for a service that also reports its errors (ADR-0012).
pub fn init_with_reporter(
    format: LogFormat,
    reporter: Option<ErrorReporter>,
) -> Result<(), TelemetryError> {
    use tracing_subscriber::util::SubscriberInitExt;

    let directives = std::env::var(FILTER_ENV).ok();
    build_subscriber(
        format,
        directives.as_deref(),
        std::io::stdout,
        startup_routes().clone(),
        reporter,
    )?
    .try_init()?;
    install_panic_hook();
    Ok(())
}

/// Logs the delivery check's event under a subscriber of its own, so no
/// [`FILTER_ENV`] value can drop it before it reaches the reporter.
pub fn send_check_event(reporter: ErrorReporter) -> Result<(), TelemetryError> {
    let subscriber = build_subscriber(
        LogFormat::Json,
        Some("error"),
        std::io::stdout,
        startup_routes().clone(),
        Some(reporter),
    )?;
    tracing::subscriber::with_default(subscriber, error_report::log_check_event);
    Ok(())
}

static STARTUP_ROUTES: std::sync::LazyLock<(routes::RouteReader, routes::RoutePublisher)> =
    std::sync::LazyLock::new(routes::registry);

pub fn startup_routes() -> &'static routes::RouteReader {
    &STARTUP_ROUTES.0
}
pub fn publish_startup_routes(
    routes: impl IntoIterator<Item = &'static str>,
) -> Result<usize, routes::AlreadyPublished> {
    STARTUP_ROUTES.1.publish(routes)
}

/// Logs panics through the installed subscriber instead of printing them to
/// stderr raw. Binaries call it before loading configuration; [`init`] calls
/// it again, which is harmless.
pub fn install_panic_hook() {
    panic::install_hook();
}

pub use panic::catch_unwind_logged;

#[cfg(test)]
mod tests {
    use super::samples::{Captured, SECRETS};
    use super::*;
    use std::fmt;

    /// Runs `log` under the production JSON subscriber; returns stdout.
    fn logged(log: impl FnOnce()) -> String {
        let sink = Captured::default();
        let subscriber = subscriber(LogFormat::Json, Some("info"), sink.clone()).expect("valid");
        tracing::subscriber::with_default(subscriber, log);
        sink.text()
    }

    /// An error whose `Debug` quotes its input, as many library errors do.
    struct LeakyError(&'static str);

    impl fmt::Debug for LeakyError {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(formatter, "LeakyError {{ input: {:?} }}", self.0)
        }
    }

    #[test]
    fn secrets_never_reach_stdout_from_a_field_message_or_debug() {
        for (kind, text, secret) in SECRETS {
            let output = logged(|| {
                tracing::info!(error = *text, "scanned field");
                tracing::info!(payload = *text, "unknown field");
                tracing::info!("message {text}");
                tracing::warn!(error = ?LeakyError(text), "debug of an error");
                tracing::info_span!("http_request", route = "/x", uri = *text)
                    .in_scope(|| tracing::info!("inside a span"));
            });
            assert!(!output.contains(secret), "{kind} leaked: {output}");
            assert_eq!(output.lines().count(), 5, "{kind}: every event is written");
        }
    }

    #[test]
    fn redacted_output_keeps_the_allowlisted_context() {
        let output = logged(|| {
            tracing::info!(
                listener = "public",
                local_addr = "127.0.0.1:8080",
                "listening"
            );
        });
        let event: serde_json::Value = serde_json::from_str(output.trim()).expect("json line");
        assert_eq!(event["message"], "listening");
        assert_eq!(event["local_addr"], "127.0.0.1:8080");
        assert_eq!(event["level"], "INFO");
    }

    #[test]
    fn log_field_shapes_reject_request_context_without_secret_patterns() {
        let output = logged(|| {
            tracing::warn!(
                route = "/reports/canary-route",
                method = "CanaryBrowser/5.0",
                error = "invalid type: string canary-property-value, expected u16",
                "request failed"
            );
        });
        let event: serde_json::Value = serde_json::from_str(output.trim()).expect("json line");
        assert_eq!(
            (&event["route"], &event["method"], &event["error"]),
            (
                &serde_json::json!("[unmatched]"),
                &serde_json::json!("OTHER"),
                &serde_json::json!(redact::REDACTED),
            ),
            "request data reached stdout: {output}"
        );
    }

    #[test]
    fn log_field_shapes_foreign_warn_keeps_only_level_and_target() {
        let output = logged(|| {
            tracing::warn!(
                target: "hyper",
                route = "/reports/canary-foreign-route",
                method = "CanaryForeignBrowser/5.0",
                "request failed"
            );
        });
        let event: serde_json::Value = serde_json::from_str(output.trim()).expect("json line");
        assert_eq!(
            event,
            serde_json::json!({ "level": "WARN", "target": "hyper" }),
            "foreign request data reached stdout: {output}"
        );
    }

    #[test]
    fn log_field_shapes_dsn_userinfo_with_ip_host_never_reaches_stdout() {
        let output = logged(|| {
            tracing::warn!(
                error = "postgres://canary_db_user:canary_db_password@192.0.2.17:5432/app",
                "connection failed"
            );
        });
        for credential in ["canary_db_user", "canary_db_password"] {
            assert!(
                !output.contains(credential),
                "DSN userinfo reached stdout: {output}"
            );
        }
    }

    #[test]
    fn log_field_shapes_request_id_requires_uuid_and_keeps_safe_context() {
        let control = logged(|| {
            tracing::info!(
                listener = "public",
                size_bytes = 512,
                request_id = "550e8400-e29b-41d4-a716-446655440000",
                "listening"
            );
        });
        let event: serde_json::Value = serde_json::from_str(control.trim()).expect("json line");
        assert_eq!(event["listener"], "public", "{control}");
        assert_eq!(event["size_bytes"], 512, "{control}");
        assert_eq!(
            event["request_id"], "550e8400-e29b-41d4-a716-446655440000",
            "{control}"
        );

        let output = logged(|| {
            tracing::info!(request_id = "0b9f-11", "request received");
        });
        let event: serde_json::Value = serde_json::from_str(output.trim()).expect("json line");
        assert_eq!(event["request_id"], redact::REDACTED, "{output}");
    }

    /// JSON and Pretty share the same safe event; config still restricts
    /// Pretty to explicit development/test environments.
    #[test]
    fn pretty_output_is_redacted_too() {
        let sink = Captured::default();
        let subscriber = subscriber(LogFormat::Pretty, Some("info"), sink.clone()).expect("valid");
        tracing::subscriber::with_default(subscriber, || {
            for (_, text, _) in SECRETS {
                tracing::info!("message {text}");
                tracing::info!(error = *text, payload = *text, "fields");
            }
        });
        let output = sink.text();
        for (kind, _, secret) in SECRETS {
            assert!(!output.contains(secret), "{kind} leaked: {output}");
        }
    }

    #[test]
    fn unset_filter_defaults_to_info() {
        assert_eq!(filter_from(None).expect("valid").to_string(), "info");
    }

    #[test]
    fn valid_directives_are_kept() {
        let filter = filter_from(Some("warn,metrilark_server=debug")).expect("valid");
        assert!(filter.to_string().contains("metrilark_server=debug"));
    }

    #[test]
    fn empty_filter_defaults_to_info() {
        assert_eq!(filter_from(Some("  ")).expect("valid").to_string(), "info");
    }

    #[test]
    fn bare_word_that_is_not_a_level_is_an_error() {
        assert!(matches!(
            filter_from(Some("inf")),
            Err(TelemetryError::InvalidFilter(_))
        ));
        assert!(matches!(
            filter_from(Some("warn,metrilark")),
            Err(TelemetryError::InvalidFilter(_))
        ));
        assert!(filter_from(Some("WARN")).is_ok());
    }

    #[test]
    fn invalid_directives_are_an_error() {
        assert!(matches!(
            filter_from(Some("metrilark=loud")),
            Err(TelemetryError::InvalidFilter(_))
        ));
    }
}
