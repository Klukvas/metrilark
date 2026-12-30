//! Process configuration: built-in TOML defaults, then `METRILARK__*`
//! environment variables, then validation. Any error stops the process at
//! start-up with a message that names the offending key (ADR-0009).

mod auth;
mod billing;
mod databases;
mod exports;
mod ingest;
mod journal;
mod ledger_archive;
mod lifecycle_copy;
mod sentry;
mod worker;

use crate::deploy::DeployEnv;
use crate::telemetry::LogFormat;
pub use auth::{AuthSecret, AuthSettings, GoogleSettings, PreviousPepperSettings, SmtpSettings};
pub use billing::{BillingProvider, BillingSettings, FakeProviderSettings};
use config::{Config, Environment, File, FileFormat};
pub use databases::{ClickHouseSettings, PostgresSettings};
pub use exports::ExportsSettings;
pub use ingest::IngestSettings;
pub use journal::{
    JournalMaintSettings, JournalSamplerSettings, LocalSlots, RoundsMode, RoundsRefused,
};
pub use ledger_archive::{LedgerArchiveLockMode, LedgerArchiveSettings};
pub use lifecycle_copy::LifecycleCopySettings;
pub use sentry::{ReportingSettings, SentrySettings};
use serde::Deserialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;
use thiserror::Error;
pub use worker::{ProcessingSettings, SaltRotatorSettings, WorkerSettings};

/// Defaults shared by every binary. Kept in the repository as a file so that
/// operators can read them without reading Rust.
pub const DEFAULTS_TOML: &str = include_str!("../../../config/default.toml");

/// Prefix of environment variables; sections and keys are separated by `__`.
pub const ENV_PREFIX: &str = "METRILARK";
const ENV_SEPARATOR: &str = "__";

const MAX_POOL_SIZE: u32 = 100;
const TIMEOUT_RANGE_MS: std::ops::RangeInclusive<u64> = 100..=60_000;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("cannot read configuration: {0}")]
    Load(#[from] config::ConfigError),
    #[error("invalid configuration:\n  - {}", .0.join("\n  - "))]
    Invalid(Vec<String>),
}

/// Where environment overrides come from. Tests pass a map so they never
/// touch the real process environment.
#[derive(Debug, Clone, Default)]
pub enum EnvSource {
    #[default]
    Process,
    Map(HashMap<String, String>),
}

/// The full configuration. Every section always has defaults, so unknown keys
/// can be rejected for all processes; each binary then resolves only the
/// secrets of the sections it actually uses.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// `METRILARK__ENV`: development, test, staging, staging-local or
    /// production; see
    /// [`crate::deploy`] for what unset means.
    #[serde(default)]
    pub env: Option<DeployEnv>,
    pub log: LogSettings,
    pub readiness: ReadinessSettings,
    pub control_db: PostgresSettings,
    /// Control-plane login for night retention (`cp_collector`); same host as
    /// `control_db`, separate credentials so the worker can hold both roles.
    pub collector_db: PostgresSettings,
    pub journal_db: PostgresSettings,
    pub journal_sampler_db: PostgresSettings,
    #[serde(default)]
    pub journal_sampler: JournalSamplerSettings,
    pub journal_maint_db: PostgresSettings,
    pub journal_maint_standby_db: PostgresSettings,
    /// Journal consumer login (`worker_reader`); never the writer's `journal_db`.
    pub journal_worker_db: PostgresSettings,
    /// Journal reader for the ledger task (`ledger_journal`); never `journal_db`.
    pub journal_ledger_db: PostgresSettings,
    /// Control-plane login for the usage ledger task (`ledger_writer`).
    pub ledger_db: PostgresSettings,
    /// Control-plane login for the deletion runner (`cp_deletion_runner`,
    /// 4-06); the worker's deletion runner opens it (S21).
    pub deletion_runner_db: PostgresSettings,
    #[serde(default)]
    pub journal_maint: JournalMaintSettings,
    pub clickhouse: ClickHouseSettings,
    /// Day builder login (ClickHouse user `builder`); same cluster as
    /// `clickhouse`, separate credentials (ADR-0006 §6 / §11).
    pub clickhouse_builder: ClickHouseSettings,
    /// Report-path login (ClickHouse user `query_ro`); same cluster as
    /// `clickhouse`, separate credentials (ADR-0006 §11 / 3-04).
    pub clickhouse_query: ClickHouseSettings,
    /// Deletion and trial-retention login (ClickHouse user `maint`, 4-06 S16):
    /// mutations, verifying reads and the zombie-INSERT check of the worker.
    pub clickhouse_maint: ClickHouseSettings,
    pub api: ApiSettings,
    pub ingest: IngestSettings,
    pub worker: WorkerSettings,
    /// Batch / backpressure profile for the journal→CH cycle (3-02 S4 library;
    /// the worker job registers in S5).
    #[serde(default)]
    pub processing: ProcessingSettings,
    pub salt_rotator: SaltRotatorSettings,
    #[serde(default)]
    pub auth: AuthSettings,
    #[serde(default)]
    pub lifecycle_copy: LifecycleCopySettings,
    /// The daily `ledger/` archive of the worker (4-07 S9); off by default.
    #[serde(default)]
    pub ledger_archive: LedgerArchiveSettings,
    /// The `exports` bucket (4-06): encrypted export files.
    #[serde(default)]
    pub exports: ExportsSettings,
    /// Payment providers (4-04); API-only, empty by default.
    #[serde(default)]
    pub billing: BillingSettings,
    /// Error reports of the services (ADR-0012); `off` by default.
    #[serde(default)]
    pub sentry: SentrySettings,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogSettings {
    pub format: LogFormat,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadinessSettings {
    pub probe_timeout_ms: u64,
}

impl ReadinessSettings {
    pub fn probe_timeout(&self) -> Duration {
        Duration::from_millis(self.probe_timeout_ms)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiSettings {
    pub listen_addr: SocketAddr,
    pub ops_listen_addr: SocketAddr,
}

// Environment overrides are strings. Lists accept JSON, with secret file
// descriptors for previous peppers; built-in TOML arrays keep their native shape.
fn json_list<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Input<T> {
        List(Vec<T>),
        Text(String),
    }
    match Input::<T>::deserialize(deserializer)? {
        Input::List(values) => Ok(values),
        Input::Text(text) => serde_json::from_str(&text)
            .map_err(|_| serde::de::Error::custom("expected a JSON configuration list")),
    }
}

impl Settings {
    /// Loads defaults and overrides from the process environment.
    pub fn load() -> Result<Self, ConfigError> {
        Self::load_from(EnvSource::Process)
    }

    pub fn load_from(env: EnvSource) -> Result<Self, ConfigError> {
        // No `try_parsing`: it would turn a password such as "0012345" into
        // the number 12345. Numeric fields are converted from strings anyway.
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
        settings.validate()?;
        Ok(settings)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        let mut errors = Vec::new();
        if !TIMEOUT_RANGE_MS.contains(&self.readiness.probe_timeout_ms) {
            errors.push(format!(
                "readiness.probe_timeout_ms: must be {}..={}, got {}",
                TIMEOUT_RANGE_MS.start(),
                TIMEOUT_RANGE_MS.end(),
                self.readiness.probe_timeout_ms
            ));
        }
        self.control_db.validate("control_db", &mut errors);
        self.collector_db.validate("collector_db", &mut errors);
        self.journal_db.validate("journal_db", &mut errors);
        self.journal_sampler_db
            .validate("journal_sampler_db", &mut errors);
        self.journal_maint_db
            .validate("journal_maint_db", &mut errors);
        self.journal_maint_standby_db
            .validate("journal_maint_standby_db", &mut errors);
        self.journal_worker_db
            .validate("journal_worker_db", &mut errors);
        self.journal_ledger_db
            .validate("journal_ledger_db", &mut errors);
        self.ledger_db.validate("ledger_db", &mut errors);
        self.deletion_runner_db
            .validate("deletion_runner_db", &mut errors);
        for (section, db) in [
            ("control_db", &self.control_db),
            ("collector_db", &self.collector_db),
            ("journal_db", &self.journal_db),
            ("journal_sampler_db", &self.journal_sampler_db),
            ("journal_maint_db", &self.journal_maint_db),
            ("journal_maint_standby_db", &self.journal_maint_standby_db),
            ("journal_worker_db", &self.journal_worker_db),
            ("journal_ledger_db", &self.journal_ledger_db),
            ("ledger_db", &self.ledger_db),
            ("deletion_runner_db", &self.deletion_runner_db),
        ] {
            // A probe that times out together with the pool reports
            // `timed_out` and loses the pool's reason; keep it strictly longer.
            if self.readiness.probe_timeout_ms <= db.acquire_timeout_ms {
                errors.push(format!(
                    "readiness.probe_timeout_ms: must exceed {section}.acquire_timeout_ms ({})",
                    db.acquire_timeout_ms
                ));
            }
        }
        if self.ingest.journal_epoch.is_some_and(|epoch| epoch <= 0) {
            errors.push("ingest.journal_epoch: must be positive".to_owned());
        }
        if !(129..=65_536).contains(&self.ingest.max_in_flight) {
            errors.push("ingest.max_in_flight: must be 129..=65536".to_owned());
        }
        if !(35..=38).contains(&self.ingest.request_timeout_secs) {
            errors.push("ingest.request_timeout_secs: must be 35..=38".to_owned());
        }
        for (index, raw) in self.ingest.sdk_releases.iter().enumerate() {
            if !valid_sdk_release(raw) {
                errors.push(format!(
                    "ingest.sdk_releases[{index}]: expected browser|node/x.y.z (≤32 ASCII bytes), got {raw:?}"
                ));
            }
        }
        self.clickhouse.validate("clickhouse", &mut errors);
        self.clickhouse_builder
            .validate("clickhouse_builder", &mut errors);
        if self.clickhouse_builder.user != "builder" {
            errors.push(
                "clickhouse_builder.user: must be `builder` (ADR-0006 §11 day builder)".to_owned(),
            );
        }
        self.clickhouse_query
            .validate("clickhouse_query", &mut errors);
        if self.clickhouse_query.user != "query_ro" {
            errors.push(
                "clickhouse_query.user: must be `query_ro` (ADR-0006 §11 report path)".to_owned(),
            );
        }
        self.clickhouse_maint
            .validate("clickhouse_maint", &mut errors);
        if self.clickhouse_maint.user != "maint" {
            errors.push(
                "clickhouse_maint.user: must be `maint` (ADR-0007 п. 8 deletion mutations)"
                    .to_owned(),
            );
        }
        self.processing.validate(&mut errors);
        self.billing.validate(&mut errors);
        self.sentry.validate(&mut errors);
        if self.log.format == LogFormat::Pretty && !crate::deploy::is_disposable(self.env) {
            // Pretty output has no field allowlist (telemetry::redact), so it
            // needs an explicit development or test environment.
            errors.push(
                "log.format: `pretty` needs env = development or test; other environments log `json`"
                    .to_owned(),
            );
        }
        require_distinct(
            &mut errors,
            "api.ops_listen_addr",
            self.api.ops_listen_addr,
            "api.listen_addr",
            self.api.listen_addr,
        );
        require_distinct(
            &mut errors,
            "ingest.ops_listen_addr",
            self.ingest.ops_listen_addr,
            "ingest.listen_addr",
            self.ingest.listen_addr,
        );
        // A rotator that cannot bind its port never starts, and salt then
        // outlives its day with nothing to report it.
        require_distinct(
            &mut errors,
            "salt_rotator.ops_listen_addr",
            self.salt_rotator.ops_listen_addr,
            "worker.ops_listen_addr",
            self.worker.ops_listen_addr,
        );
        if errors.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Invalid(errors))
        }
    }
}

/// Why `url` is not a plain `http(s)://host[:port][/path]`, if it is not.
fn clickhouse_url_problem(url: &str) -> Option<&'static str> {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return Some("must start with http:// or https://");
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return Some("must name a host");
    }
    if authority.contains('@') {
        return Some(
            "must not carry credentials; use clickhouse.user and clickhouse.password_file",
        );
    }
    if url.chars().any(char::is_whitespace) {
        return Some("must not contain whitespace");
    }
    None
}

/// `browser/1.2.3` / `node/0.1.0`, ≤32 ASCII bytes (operations «Версии SDK»).
fn valid_sdk_release(raw: &str) -> bool {
    if raw.len() > 32 || !raw.is_ascii() {
        return false;
    }
    let Some((name, version)) = raw.split_once('/') else {
        return false;
    };
    if !matches!(name, "browser" | "node") {
        return false;
    }
    let mut parts = version.split('.');
    let Some(major) = parts.next() else {
        return false;
    };
    let Some(minor) = parts.next() else {
        return false;
    };
    let Some(patch) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    [major, minor, patch].into_iter().all(|part| {
        !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_digit())
            && part.parse::<i16>().ok().is_some_and(|n| n >= 0)
    })
}

/// An S3 endpoint: https without credentials in the URL; plain http only in
/// development and test, or from staging-local to a loopback host (D-4, 4-14).
fn s3_endpoint_ok(endpoint: &str, env: Option<DeployEnv>) -> bool {
    url::Url::parse(endpoint).ok().is_some_and(|url| {
        let host = url.host_str();
        let plain_allowed = crate::deploy::is_disposable(env)
            || host.is_some_and(|host| crate::deploy::plain_loopback_allowed(env, host));
        (url.scheme() == "https" || (plain_allowed && url.scheme() == "http"))
            && host.is_some()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

fn require_non_empty(errors: &mut Vec<String>, section: &str, key: &str, value: &str) {
    if value.trim().is_empty() {
        errors.push(format!("{section}.{key}: must not be empty"));
    }
}

fn require_timeout(errors: &mut Vec<String>, section: &str, key: &str, value_ms: u64) {
    if !TIMEOUT_RANGE_MS.contains(&value_ms) {
        errors.push(format!(
            "{section}.{key}: must be {}..={}, got {value_ms}",
            TIMEOUT_RANGE_MS.start(),
            TIMEOUT_RANGE_MS.end()
        ));
    }
}

fn require_single_secret_source(
    errors: &mut Vec<String>,
    section: &str,
    has_inline: bool,
    has_file: bool,
) {
    if has_inline && has_file {
        errors.push(format!(
            "{section}.password: set either `password` or `password_file`, not both"
        ));
    }
}

fn require_distinct(
    errors: &mut Vec<String>,
    key: &str,
    addr: SocketAddr,
    other_key: &str,
    other: SocketAddr,
) {
    // Port 0 asks the OS for a free port, so two zeros do not collide.
    let same_host = addr.ip() == other.ip() || covers(addr, other) || covers(other, addr);
    if addr.port() != 0 && addr.port() == other.port() && same_host {
        errors.push(format!("{key}: must differ from {other_key} ({other})"));
    }
}

/// An unspecified address takes its port on every address it stands for:
/// `0.0.0.0` on every IPv4 one, `[::]` on IPv4 ones too where the socket is
/// dual-stack.
fn covers(wildcard: SocketAddr, other: SocketAddr) -> bool {
    wildcard.ip().is_unspecified() && (wildcard.is_ipv6() || other.is_ipv4())
}

#[cfg(test)]
mod ingest_settings_tests {
    use super::*;

    #[test]
    fn sdk_releases_accept_empty_and_valid_pairs_and_reject_bad_format() {
        let empty = Settings::load_from(EnvSource::Map(HashMap::from([(
            "METRILARK__INGEST__SDK_RELEASES".to_owned(),
            "[]".to_owned(),
        )])))
        .expect("empty list");
        assert!(empty.ingest.sdk_releases.is_empty());
        let ok = Settings::load_from(EnvSource::Map(HashMap::from([(
            "METRILARK__INGEST__SDK_RELEASES".to_owned(),
            r#"["browser/0.1.0","node/0.1.0"]"#.to_owned(),
        )])))
        .expect("valid list");
        assert_eq!(ok.ingest.sdk_releases.len(), 2);
        let err = Settings::load_from(EnvSource::Map(HashMap::from([(
            "METRILARK__INGEST__SDK_RELEASES".to_owned(),
            r#"["browser/1.2"]"#.to_owned(),
        )])))
        .expect_err("bad semver");
        assert!(err.to_string().contains("ingest.sdk_releases[0]:"));
    }

    #[test]
    fn ingest_limits_and_epoch_are_validated_by_key() {
        for (key, values) in [
            (
                "MAX_IN_FLIGHT",
                vec![
                    ("0", false),
                    ("128", false),
                    ("129", true),
                    ("65536", true),
                    ("65537", false),
                ],
            ),
            (
                "REQUEST_TIMEOUT_SECS",
                vec![
                    ("0", false),
                    ("34", false),
                    ("35", true),
                    ("38", true),
                    ("39", false),
                ],
            ),
            (
                "JOURNAL_EPOCH",
                vec![("0", false), ("-1", false), ("1", true)],
            ),
        ] {
            for (value, valid) in values {
                let settings = Settings::load_from(EnvSource::Map(HashMap::from([(
                    format!("METRILARK__INGEST__{key}"),
                    value.to_owned(),
                )])));
                if valid {
                    assert!(settings.is_ok(), "{key}={value}: {settings:?}");
                } else {
                    assert!(
                        settings
                            .unwrap_err()
                            .to_string()
                            .contains(&format!("ingest.{}:", key.to_lowercase()))
                    );
                }
            }
        }
    }
}
