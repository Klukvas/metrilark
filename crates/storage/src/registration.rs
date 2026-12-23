//! A narrow business operation; callers never need SQLx types or direct address access.

use std::future::Future;

use metrilark_core::config::PostgresSettings;
use uuid::Uuid;

/// Stable UUID value shared with callers, independent of PostgreSQL client types.
pub type RegistrationRequestId = Uuid;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("registration_expiry_failed")]
pub struct RegistrationExpiryError;

/// The server owns expiration time and atomic outbox cancellation (G5).
pub trait RegistrationExpiryRepository: Send + Sync {
    fn expire(
        &self,
        request_id: RegistrationRequestId,
    ) -> impl Future<Output = Result<(), RegistrationExpiryError>> + Send;
}

/// Must be configured with the dedicated cp_janitor login; SET ROLE is never used.
#[derive(Clone)]
pub struct PgRegistrationExpiryRepository {
    pool: sqlx::PgPool,
}

impl std::fmt::Debug for PgRegistrationExpiryRepository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgRegistrationExpiryRepository")
            .finish_non_exhaustive()
    }
}

impl PgRegistrationExpiryRepository {
    pub fn new(settings: &PostgresSettings) -> Result<Self, RegistrationExpiryError> {
        let pool = super::postgres::lazy_pool(settings, "control_db")
            .map_err(|_| RegistrationExpiryError)?;
        Ok(Self { pool })
    }
}

impl RegistrationExpiryRepository for PgRegistrationExpiryRepository {
    async fn expire(
        &self,
        request_id: RegistrationRequestId,
    ) -> Result<(), RegistrationExpiryError> {
        sqlx::query!("SELECT public.registration_request_expire($1)", request_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(|_| RegistrationExpiryError)
    }
}
