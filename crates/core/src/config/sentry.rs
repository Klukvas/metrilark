//! `[sentry]`: where the services report their errors (ADR-0012).

use config::{Config, Environment, File, FileFormat};
use secrecy::{ExposeSecret, SecretString};
use sentry::types::{Dsn, Scheme};
use serde::Deserialize;

use super::{ConfigError, DEFAULTS_TOML, ENV_PREFIX, ENV_SEPARATOR, EnvSource};
use crate::deploy::DeployEnv;

/// The literal that switches reporting off, and the default.
const OFF: &str = "off";
const MAX_RELEASE_BYTES: usize = 64;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SentrySettings {
    /// `off` or an https DSN. Kept out of `Debug` output.
    dsn: SecretString,
    release: String,
}

impl Default for SentrySettings {
    fn default() -> Self {
        Self {
            dsn: SecretString::from(OFF),
            release: String::new(),
        }
    }
}

impl SentrySettings {
    /// The destination; `None` when reporting is off. A value
    /// [`Self::validate`] refuses also reads as off.
    pub fn dsn(&self) -> Option<Dsn> {
        parse_dsn(self.dsn.expose_secret()).ok().flatten()
    }

    /// The configured release name, when there is one.
    pub fn release(&self) -> Option<&str> {
        Some(self.release.as_str()).filter(|release| !release.is_empty())
    }

    /// The messages name the key and never quote the value.
    pub(super) fn validate(&self, errors: &mut Vec<String>) {
        if let Err(problem) = parse_dsn(self.dsn.expose_secret()) {
            errors.push(format!("sentry.dsn: {problem}"));
        }
        let shaped = self.release.len() <= MAX_RELEASE_BYTES
            && self
                .release
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.@+-".contains(&byte));
        if !shaped {
            errors.push(format!(
                "sentry.release: at most {MAX_RELEASE_BYTES} of A-Z a-z 0-9 _ . @ + -"
            ));
        }
    }
}

/// What the delivery check reads: the keys a service reports with, from the
/// same sources, and no other section, so it needs none of their secrets.
#[derive(Debug, Clone, Deserialize)]
pub struct ReportingSettings {
    #[serde(default)]
    pub env: Option<DeployEnv>,
    #[serde(default)]
    pub sentry: SentrySettings,
}

impl ReportingSettings {
    pub fn load() -> Result<Self, ConfigError> {
        Self::load_from(EnvSource::Process)
    }

    pub fn load_from(env: EnvSource) -> Result<Self, ConfigError> {
        let mut environment = Environment::with_prefix(ENV_PREFIX)
            .prefix_separator(ENV_SEPARATOR)
            .separator(ENV_SEPARATOR);
        if let EnvSource::Map(map) = env {
            environment = environment.source(Some(map));
        }
        let settings: Self = Config::builder()
            .add_source(File::from_str(DEFAULTS_TOML, FileFormat::Toml))
            .add_source(environment)
            .build()?
            .try_deserialize()?;
        let mut errors = Vec::new();
        settings.sentry.validate(&mut errors);
        if errors.is_empty() {
            Ok(settings)
        } else {
            Err(ConfigError::Invalid(errors))
        }
    }
}

fn parse_dsn(value: &str) -> Result<Option<Dsn>, &'static str> {
    const PROBLEM: &str = "must be `off` or an https DSN (https://<key>@<host>/<project>)";
    if value == OFF {
        return Ok(None);
    }
    let dsn: Dsn = value.parse().map_err(|_| PROBLEM)?;
    if dsn.scheme() != Scheme::Https {
        return Err(PROBLEM);
    }
    if is_sentry_outside_eu(dsn.host()) {
        return Err("a sentry.io DSN must be in the EU region (a host under de.sentry.io)");
    }
    Ok(Some(dsn))
}

/// Error events are promised to stay in the EU (ADR-0012). Hosts outside
/// sentry.io are ours to run and are not judged.
fn is_sentry_outside_eu(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    // The bare host is the legacy US address.
    (host == "sentry.io" || host.ends_with(".sentry.io")) && !host.ends_with(".de.sentry.io")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::config::{ConfigError, EnvSource, Settings};
    use crate::telemetry::ErrorReporter;

    fn load(dsn: Option<&str>) -> Result<Settings, ConfigError> {
        let mut environment = HashMap::from(
            [
                "CONTROL_DB",
                "COLLECTOR_DB",
                "JOURNAL_DB",
                "JOURNAL_SAMPLER_DB",
                "JOURNAL_MAINT_DB",
                "JOURNAL_MAINT_STANDBY_DB",
                "JOURNAL_WORKER_DB",
                "JOURNAL_LEDGER_DB",
                "LEDGER_DB",
                "DELETION_RUNNER_DB",
                "CLICKHOUSE",
                "CLICKHOUSE_BUILDER",
                "CLICKHOUSE_QUERY",
                "CLICKHOUSE_MAINT",
            ]
            .map(|section| (format!("METRILARK__{section}__PASSWORD"), "x".to_owned())),
        );
        if let Some(dsn) = dsn {
            environment.insert("METRILARK__SENTRY__DSN".to_owned(), dsn.to_owned());
        }
        Settings::load_from(EnvSource::Map(environment))
    }

    #[test]
    fn reporting_is_off_by_default_and_by_the_literal() {
        for value in [None, Some("off")] {
            let settings = load(value).expect("valid");
            assert!(settings.sentry.dsn().is_none(), "{value:?}");
            assert!(ErrorReporter::from_settings(&settings, "api", "0.0.0").is_none());
        }
    }

    #[test]
    fn an_https_dsn_is_accepted_and_stays_out_of_debug_output() {
        let settings = load(Some("https://publickey@example.invalid/1")).expect("valid");
        assert!(settings.sentry.dsn().is_some());
        assert!(!format!("{:?}", settings.sentry).contains("publickey"));
    }

    #[test]
    fn anything_else_stops_the_start_without_quoting_the_value() {
        for value in [
            "",
            "OFF",
            "disabled",
            "http://public@example.invalid/1",
            "https://example.invalid/1",
            "https://public@example.invalid",
        ] {
            let error = load(Some(value)).expect_err(value).to_string();
            assert!(error.contains("sentry.dsn: must be `off`"), "{error}");
            assert!(!error.contains("example.invalid"), "{error}");
        }
    }

    #[test]
    fn a_sentry_io_dsn_outside_the_eu_stops_the_start() {
        for host in [
            "o0.ingest.us.sentry.io",
            "o0.ingest.sentry.io",
            "O0.INGEST.US.SENTRY.IO",
            "o0.ingest.us.sentry.io.",
            "de.sentry.io",
            "sentry.io",
            "SENTRY.IO",
            "o123.ingest.sentry.io",
        ] {
            let error = load(Some(&format!("https://publickey@{host}/1")))
                .expect_err(host)
                .to_string();
            assert!(error.contains("must be in the EU region"), "{error}");
            assert!(!error.contains("publickey"), "{error}");
            assert!(!error.to_ascii_lowercase().contains(".ingest"), "{error}");
        }
    }

    #[test]
    fn an_eu_or_self_hosted_dsn_is_accepted() {
        for host in [
            "o0.ingest.de.sentry.io",
            "errors.example.invalid",
            "sentry.io.example.invalid",
            "notsentry.io",
        ] {
            let settings = load(Some(&format!("https://publickey@{host}/1"))).expect(host);
            assert!(settings.sentry.dsn().is_some(), "{host}");
        }
    }
}
