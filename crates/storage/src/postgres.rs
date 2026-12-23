//! PostgreSQL pools for the control plane and the ingestion journal.

use metrilark_core::config::PostgresSettings;
use metrilark_core::health::{Probe, ProbeError, ProbeFuture};
use metrilark_core::secret::SecretError;
use secrecy::{ExposeSecret, SecretString};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

/// How one session of `section` logs in. For a job that owns its sessions
/// (the journal sampler and the journal maintenance) instead of sharing a
/// pool; a binary gets the options here and never names the driver itself.
///
/// `section` names the config section (`control_db`, `journal_db`) in errors.
pub fn connect_options(
    settings: &PostgresSettings,
    section: &str,
) -> Result<PgConnectOptions, SecretError> {
    let password = settings.password(section)?;
    Ok(PgConnectOptions::new()
        .host(&settings.host)
        .port(settings.port)
        .username(&settings.user)
        .password(password.expose_secret())
        .database(&settings.database)
        .application_name(&format!("metrilark-{section}")))
}

/// A login read from a credential file. The password leaves this value only
/// through [`with_login`]; `Debug` never prints it.
pub struct LoginCredential {
    user: String,
    password: SecretString,
}

impl LoginCredential {
    pub fn new(user: &str, password: String) -> Self {
        Self {
            user: user.to_owned(),
            password: SecretString::from(password),
        }
    }

    pub fn user(&self) -> &str {
        &self.user
    }
}

impl std::fmt::Debug for LoginCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LoginCredential({}, [REDACTED])", self.user)
    }
}

/// The endpoint's options with this login; every other option is kept.
pub fn with_login(options: PgConnectOptions, credential: &LoginCredential) -> PgConnectOptions {
    options
        .username(&credential.user)
        .password(credential.password.expose_secret())
}

/// Builds a pool without connecting, so a process can start, report itself
/// unready and recover when the database comes back.
pub fn lazy_pool(settings: &PostgresSettings, section: &str) -> Result<PgPool, SecretError> {
    Ok(PgPoolOptions::new()
        .max_connections(settings.max_connections)
        .acquire_timeout(settings.acquire_timeout())
        .connect_lazy_with(connect_options(settings, section)?))
}

/// Readiness probe: one `SELECT 1` through the pool.
#[derive(Debug, Clone)]
pub struct PostgresProbe {
    name: &'static str,
    pool: PgPool,
}

impl PostgresProbe {
    pub fn new(name: &'static str, pool: PgPool) -> Self {
        Self { name, pool }
    }
}

impl Probe for PostgresProbe {
    fn name(&self) -> &'static str {
        self.name
    }

    fn check(&self) -> ProbeFuture<'_> {
        Box::pin(async move {
            sqlx::query("SELECT 1")
                .execute(&self.pool)
                .await
                .map(|_| ())
                .map_err(|error| ProbeError::new(error.to_string()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_login_sets_only_the_user_and_password() {
        let endpoint = PgConnectOptions::new_without_pgpass()
            .host("127.0.0.1")
            .port(6543)
            .database("metrilark")
            .application_name("metrilark-test");
        let credential = LoginCredential::new("archive_observer", "pw-fixture-1".to_owned());
        let options = with_login(endpoint.clone(), &credential);
        let expected = endpoint
            .username("archive_observer")
            .password("pw-fixture-1");
        assert_eq!(format!("{options:?}"), format!("{expected:?}"));
        assert_eq!(options.get_username(), "archive_observer");
        assert_eq!(options.get_host(), "127.0.0.1");
        assert_eq!(options.get_port(), 6543);
        assert_eq!(options.get_database(), Some("metrilark"));
        assert_eq!(options.get_application_name(), Some("metrilark-test"));
    }

    #[test]
    fn credential_debug_hides_the_password() {
        let credential = LoginCredential::new("ledger_writer", "pw-fixture-2".to_owned());
        let printed = format!("{credential:?} {credential:#?}");
        assert!(!printed.contains("pw-fixture-2"), "{printed}");
        assert!(printed.contains("ledger_writer"));
    }
}
