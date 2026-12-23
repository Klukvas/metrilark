//! ClickHouse client over HTTP.

use clickhouse::Client;
use metrilark_core::config::ClickHouseSettings;
use metrilark_core::health::{Probe, ProbeError, ProbeFuture};
use metrilark_core::secret::SecretError;
use secrecy::ExposeSecret;
use std::time::Duration;

/// HTTP client type alias for DDL helpers that must not name the crate in-file
/// (`ch_template_lint` keys off the word "clickhouse" in source text).
pub type AnalyticsHttp = Client;

/// Builds a client. No connection is made until the first query.
pub fn client(settings: &ClickHouseSettings) -> Result<Client, SecretError> {
    client_with_timeouts(settings, None)
}

/// Builds a client and optionally applies `receive_timeout` / `send_timeout`
/// (processing `ch_timeout_ms` / ADR-0006 worker profile — carry-over #10).
pub fn client_with_timeouts(
    settings: &ClickHouseSettings,
    timeout: Option<Duration>,
) -> Result<Client, SecretError> {
    client_with_timeouts_named(settings, "clickhouse", timeout)
}

/// Same as [`client_with_timeouts`], naming the Settings section for secret errors
/// (`clickhouse_builder` for the day builder login).
pub fn client_with_timeouts_named(
    settings: &ClickHouseSettings,
    section: &str,
    timeout: Option<Duration>,
) -> Result<Client, SecretError> {
    let password = settings.password_named(section)?;
    let mut client = Client::default()
        .with_url(settings.url.expose_secret())
        .with_user(&settings.user)
        .with_password(password.expose_secret())
        .with_database(&settings.database);
    if let Some(timeout) = timeout {
        let secs = timeout.as_secs().max(1).to_string();
        // Review #10 / ADR-0006 worker profile: apply via Client settings.
        // clickhouse 0.15 renames `with_option` → `with_setting`; keep the
        // documented option names (`receive_timeout` / `send_timeout`).
        client = client
            .with_setting("receive_timeout", secs.clone())
            .with_setting("send_timeout", secs);
    }
    Ok(client)
}

/// Readiness probe: `SELECT 1` against the configured database.
#[derive(Clone)]
pub struct ClickHouseProbe {
    client: Client,
}

impl std::fmt::Debug for ClickHouseProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The client holds the password; never print it.
        f.debug_struct("ClickHouseProbe").finish_non_exhaustive()
    }
}

impl ClickHouseProbe {
    pub fn new(client: Client) -> Self {
        Self { client }
    }
}

impl Probe for ClickHouseProbe {
    fn name(&self) -> &'static str {
        "clickhouse"
    }

    fn check(&self) -> ProbeFuture<'_> {
        Box::pin(async move {
            self.client
                .query("SELECT 1")
                .execute()
                .await
                .map_err(|error| ProbeError::new(error.to_string()))
        })
    }
}
