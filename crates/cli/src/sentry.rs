//! `metrilark sentry check`: one synthetic error report, so delivery can be
//! confirmed without waiting for a real error (ADR-0012). It loads the
//! `[sentry]` section and the environment name only, and never prints the DSN.

use metrilark_core::config::{ConfigError, ReportingSettings};
use metrilark_core::telemetry::{self, Delivery, ErrorReporter, LogFormat};

use crate::{REPORTED, output};

pub(super) fn check() -> Result<(), &'static str> {
    let settings = ReportingSettings::load().map_err(|error| refused(&error))?;
    if settings.sentry.dsn().is_none() {
        return output("error reporting is off (sentry.dsn = off): nothing sent\n");
    }
    let reporter = ErrorReporter::from_reporting(&settings, "cli", env!("CARGO_PKG_VERSION"))
        .ok_or("sentry_check_transport_unavailable")?;
    telemetry::init_with_reporter(LogFormat::Json, Some(reporter.clone()))
        .map_err(|_| "telemetry_initialization_failed")?;
    telemetry::log_check_event();
    match reporter.delivery() {
        Delivery::Accepted => output("error report accepted by the receiver\n"),
        Delivery::Refused(status) => {
            eprintln!("error report refused by the receiver: HTTP {status}");
            Err("sentry_check_refused")
        }
        Delivery::NotDelivered => Err("sentry_check_not_delivered"),
    }
}

/// Validation problems name the key and never quote the value; a load error
/// of the config library may, so only its code is printed.
fn refused(error: &ConfigError) -> &'static str {
    let ConfigError::Invalid(problems) = error else {
        return "sentry_configuration_invalid";
    };
    for problem in problems {
        eprintln!("{problem}");
    }
    eprintln!("sentry_configuration_invalid");
    REPORTED
}
