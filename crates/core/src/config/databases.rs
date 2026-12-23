//! PostgreSQL and ClickHouse connection settings and their checks.

use super::{
    MAX_POOL_SIZE, clickhouse_url_problem, require_non_empty, require_single_secret_source,
    require_timeout,
};
use crate::secret::{self, SecretError};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostgresSettings {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub database: String,
    pub max_connections: u32,
    /// How long a caller waits for a pooled connection, including connecting.
    pub acquire_timeout_ms: u64,
    #[serde(default)]
    pub password: Option<SecretString>,
    #[serde(default)]
    pub password_file: Option<PathBuf>,
}

impl PostgresSettings {
    pub fn acquire_timeout(&self) -> Duration {
        Duration::from_millis(self.acquire_timeout_ms)
    }

    /// `section` is the config section name, used in error messages.
    pub fn password(&self, section: &str) -> Result<SecretString, SecretError> {
        secret::resolve(
            &format!("{section}.password"),
            self.password.as_ref(),
            self.password_file.as_deref(),
        )
    }

    pub(super) fn validate(&self, section: &str, errors: &mut Vec<String>) {
        require_non_empty(errors, section, "host", &self.host);
        require_non_empty(errors, section, "user", &self.user);
        require_non_empty(errors, section, "database", &self.database);
        if self.port == 0 {
            errors.push(format!("{section}.port: must not be 0"));
        }
        if !(1..=MAX_POOL_SIZE).contains(&self.max_connections) {
            errors.push(format!(
                "{section}.max_connections: must be 1..={MAX_POOL_SIZE}, got {}",
                self.max_connections
            ));
        }
        require_timeout(
            errors,
            section,
            "acquire_timeout_ms",
            self.acquire_timeout_ms,
        );
        require_single_secret_source(
            errors,
            section,
            secret::given_secret(self.password.as_ref()).is_some(),
            secret::given_path(self.password_file.as_deref()).is_some(),
        );
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClickHouseSettings {
    pub url: SecretString,
    pub user: String,
    pub database: String,
    #[serde(default)]
    pub password: Option<SecretString>,
    #[serde(default)]
    pub password_file: Option<PathBuf>,
}

impl ClickHouseSettings {
    pub fn password(&self) -> Result<SecretString, SecretError> {
        self.password_named("clickhouse")
    }

    pub fn password_named(&self, section: &str) -> Result<SecretString, SecretError> {
        secret::resolve(
            &format!("{section}.password"),
            self.password.as_ref(),
            self.password_file.as_deref(),
        )
    }

    pub(super) fn validate(&self, section: &str, errors: &mut Vec<String>) {
        // The value is never echoed: a URL can carry a password.
        if let Some(problem) = clickhouse_url_problem(self.url.expose_secret()) {
            errors.push(format!("{section}.url: {problem}"));
        }
        require_non_empty(errors, section, "user", &self.user);
        require_non_empty(errors, section, "database", &self.database);
        require_single_secret_source(
            errors,
            section,
            secret::given_secret(self.password.as_ref()).is_some(),
            secret::given_path(self.password_file.as_deref()).is_some(),
        );
    }
}
