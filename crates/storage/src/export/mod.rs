//! Control-plane SQL of export jobs (4-06 S9, S11, S12): `createExport`,
//! `listExports`, `getExport`, the export job and `downloadExport`. The role
//! is `cp_api` (the path decides it, `scripts/ci/cp_auth_queries.py`); the key
//! column `enc_identity` is read only through `export_open` (open.rs).
//! Admission reuses the project guard: membership, organization state and
//! role, then the project and its state, in one transaction.
mod create;
mod job;
mod limits;
mod open;
mod queue;
mod read;
mod steps;

pub use create::{ExportCreated, ExportProject};
pub use job::{ExportWork, FailCode, PgExportJobs, ReadyFile, RunningExport, SLOT_LOCKS, SlotRun};
pub use limits::{
    CONCURRENT_RETRY_SECS, MAX_CONCURRENT, MAX_PER_WINDOW, STORAGE_BUDGET_BYTES, STORAGE_RETRY_SECS,
};
pub use open::OpenedExport;

use crate::auth::PgAuth;
use crate::projects::ProjectError;
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// Why an export operation is refused.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    /// Session, admission, project, restore pause, the organization limits
    /// (`RateLimited`) or the database itself.
    #[error(transparent)]
    Project(#[from] ProjectError),
    /// The stored export objects of the service are over their budget
    /// (decision D-4): no job is created until files expire.
    #[error("export_storage_budget")]
    StorageBudget,
    /// `downloadExport` of a job that is queued, running or failed.
    #[error("export_not_ready")]
    NotReady,
    /// `downloadExport` past `expires_at`, of an expired job, of one whose
    /// key is gone, or of one a held property key touches.
    #[error("export_expired")]
    Expired,
    /// A `ready` row without the object key, sizes or key of the shape the
    /// job writes: the file cannot be served.
    #[error("export_row_damaged")]
    Damaged,
}

/// One `export` row as the API shows it; `enc_identity` and the encrypted
/// object's size stay in the database.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportView {
    pub id: Uuid,
    pub project_id: Uuid,
    pub state: String,
    pub request: serde_json::Value,
    pub plaintext_size: Option<i64>,
    pub error_code: Option<String>,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Clone)]
pub struct PgExports {
    pool: sqlx::PgPool,
}
impl std::fmt::Debug for PgExports {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgExports").finish_non_exhaustive()
    }
}
impl PgAuth {
    pub fn exports(&self) -> PgExports {
        PgExports {
            pool: self.pool.clone(),
        }
    }
}
