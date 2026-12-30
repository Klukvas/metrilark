//! Primary-only authentication persistence. SQL and database errors stay here.
mod account;
mod credentials;
mod db_error;
mod google;
mod requests;
#[cfg(feature = "test-hooks")]
pub mod timing;
pub(crate) mod tokens;
pub(crate) mod transaction;

pub use google::{GoogleError, GoogleLink, GoogleLogin, PasswordState, SignInMethods};

use chrono::{DateTime, NaiveDate, Utc};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::{EmailForms, SessionDigest, StoredPassword};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("auth_storage_unavailable")]
    Unavailable,
    #[error("unauthorized")]
    Unauthorized,
    #[error("token_invalid")]
    TokenInvalid,
    #[error("already_exists")]
    AlreadyExists,
    #[error("reauth_required")]
    ReauthenticationRequired,
    #[error("rate_limited")]
    UserRateLimited { retry_after: u64 },
    #[error("not_found")]
    NotFound,
    #[error("invalid_input")]
    InvalidInput,
    /// A stored row no longer parses (manual edit, parser upgrade). Callers answer
    /// like Unavailable; the mail worker fails that one row and moves on.
    #[error("stored_data_invalid")]
    StoredDataInvalid,
}

#[derive(Clone)]
pub struct PgAuth {
    pub(crate) pool: sqlx::PgPool,
    #[cfg(feature = "test-hooks")]
    pub timing: timing::Timing,
}
impl std::fmt::Debug for PgAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgAuth").finish_non_exhaustive()
    }
}
impl PgAuth {
    #[cfg(feature = "test-hooks")]
    pub fn with_timing(self, timing: timing::Timing) -> Self {
        Self { timing, ..self }
    }
    /// Fault injection after response admission, isolated to this fixture's pool.
    #[cfg(feature = "test-hooks")]
    pub async fn close_pool_for_test(&self) {
        self.pool.close().await;
    }
    pub fn new(settings: &PostgresSettings) -> Result<Self, AuthError> {
        if settings.user != "cp_api" {
            return Err(AuthError::InvalidInput);
        }
        Ok(Self {
            pool: super::postgres::lazy_pool(settings, "control_db")
                .map_err(|_| AuthError::Unavailable)?,
            #[cfg(feature = "test-hooks")]
            timing: timing::Timing::default(),
        })
    }
    /// Refuses with Unavailable when the database cannot take writes (a standby
    /// after failover, or a read-only session default). Login, register, recovery
    /// and email change call it first: they write only for some addresses, so a
    /// read-only database would otherwise answer existing and unknown addresses
    /// differently (contract 0-40).
    pub async fn ensure_writable(&self) -> Result<(), AuthError> {
        let row = sqlx::query!("/*cp:auth_writable*/ SELECT pg_is_in_recovery() AS recovery,current_setting('transaction_read_only') AS read_only")
            .fetch_one(&self.pool)
            .await
            .map_err(AuthError::db)?;
        match (row.recovery, row.read_only.as_deref()) {
            (Some(false), Some("off")) => Ok(()),
            _ => Err(AuthError::read_only()),
        }
    }
    pub fn probe(&self) -> super::postgres::PostgresProbe {
        super::postgres::PostgresProbe::new("control_db", self.pool.clone())
    }
}

#[derive(Debug, Clone)]
pub struct NewSession {
    pub digest: SessionDigest,
    pub device_label: String,
}
#[derive(Clone)]
pub struct PasswordCandidate {
    pub user_id: Uuid,
    pub password: StoredPassword,
    pub(crate) authenticator_id: Uuid,
    pub(crate) updated_at: DateTime<Utc>,
    pub(crate) observed_at: DateTime<Utc>,
}
impl std::fmt::Debug for PasswordCandidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PasswordCandidate([REDACTED])")
    }
}
#[derive(Clone)]
pub struct UserView {
    pub id: Uuid,
    pub email: EmailForms,
    pub name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub authz_version: i64,
    pub trial_available: bool,
    pub email_change_pending: bool,
}
impl std::fmt::Debug for UserView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UserView([REDACTED])")
    }
}
#[derive(Debug, Clone)]
pub struct SessionView {
    pub user: UserView,
    pub public_id: Uuid,
    pub created_at: DateTime<Utc>,
    pub idle_expires_at: DateTime<Utc>,
    pub absolute_expires_at: DateTime<Utc>,
    pub reauthenticated_until: Option<DateTime<Utc>>,
}
#[derive(Debug, Clone)]
pub struct SessionItem {
    pub public_id: Uuid,
    pub device_label: String,
    pub created_at: DateTime<Utc>,
    pub last_active_on: NaiveDate,
    pub current: bool,
}
#[derive(Debug, Clone)]
pub struct SecurityEvent {
    pub id: Uuid,
    pub at: DateTime<Utc>,
    pub kind: String,
    pub device_label: Option<String>,
    pub count: i64,
    pub first_at: DateTime<Utc>,
    pub last_at: DateTime<Utc>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Registration,
    Recovery,
    EmailChange,
}
impl TokenKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Registration => "registration",
            Self::Recovery => "recovery",
            Self::EmailChange => "email_change",
        }
    }
}
