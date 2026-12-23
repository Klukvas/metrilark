//! Project control operations. Authorization and writes share one primary transaction.
mod audit;
mod backend_keys;
mod cancellation;
mod deletion;
mod deletion_letters;
pub(crate) mod diag_shared;
mod diagnostic_tokens;
mod diagnostics;
mod environments;
mod event_names;
mod funnels;
mod goals;
pub(crate) mod guard;
mod portfolio;
mod project;
mod property_key_list;
mod property_keys;
mod report;
mod report_reader;
mod settings;

use crate::auth::{AuthError, PgAuth};
use chrono::{DateTime, Utc};
use metrilark_control::authz::Denial;
pub use metrilark_control::project::{ProjectInput, SettingsPatch};
use sqlx::Error;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("projects_storage_unavailable")]
    Unavailable,
    #[error("unauthorized")]
    Unauthorized,
    #[error("denied")]
    Denied(Denial),
    #[error("not_found")]
    NotFound,
    #[error("project_deleting")]
    ProjectDeleting,
    #[error("reauth_required")]
    ReauthenticationRequired,
    #[error("limit_exceeded")]
    LimitExceeded,
    #[error("already_exists")]
    AlreadyExists,
    #[error("rate_limited")]
    RateLimited {
        retry_after: u64,
        scope: &'static str,
    },
    #[error("precondition_required")]
    PreconditionRequired,
    #[error("version_conflict")]
    VersionConflict,
    #[error("invalid_state")]
    InvalidState,
    #[error("deletion_rate_limited")]
    DeletionRateLimited { retry_after: u64 },
    #[error("invalid_lifecycle_state")]
    InvalidLifecycleState,
    #[error("deletion_not_cancellable")]
    DeletionNotCancellable,
    #[error("lifecycle_copy_unavailable")]
    CopyUnavailable,
    #[error("lifecycle_lock_timeout")]
    LockTimeout,
    #[error("reports_restoring")]
    ReportsRestoring,
    #[error("validation_failed")]
    Validation { path: String, code: &'static str },
}
impl ProjectError {
    pub(crate) fn db(error: Error) -> Self {
        AuthError::db(error);
        Self::Unavailable
    }
}
impl From<Denial> for ProjectError {
    fn from(error: Denial) -> Self {
        Self::Denied(error)
    }
}
impl From<AuthError> for ProjectError {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::Unauthorized => Self::Unauthorized,
            _ => Self::Unavailable,
        }
    }
}
impl From<metrilark_control::project::Validation> for ProjectError {
    fn from(error: metrilark_control::project::Validation) -> Self {
        Self::Validation {
            path: error.path,
            code: error.code,
        }
    }
}
#[derive(Clone)]
pub struct PgProjects {
    pool: sqlx::PgPool,
    deletion_keys: Option<std::sync::Arc<metrilark_identity::SessionKeys>>,
}
impl std::fmt::Debug for PgProjects {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgProjects").finish_non_exhaustive()
    }
}
impl PgAuth {
    pub fn projects(&self) -> PgProjects {
        PgProjects {
            pool: self.pool.clone(),
            deletion_keys: None,
        }
    }
}
#[derive(Debug, Clone)]
pub struct ProjectView {
    pub id: Uuid,
    pub organization_id: Uuid,
    pub name: String,
    pub timezone: String,
    pub primary_goal_id: Option<Uuid>,
    pub timezone_change: Option<TimezoneChange>,
    pub lifecycle_state: String,
    pub deletion: Option<ProjectDeletionSummary>,
    pub held_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}
#[derive(Debug, Clone)]
pub struct TimezoneChange {
    pub timezone: String,
    pub effective_at: DateTime<Utc>,
}
#[derive(Debug, Clone)]
pub struct ProjectDeletionSummary {
    pub requested_at: DateTime<Utc>,
    pub purge_after: DateTime<Utc>,
    pub cancel_pending_at: Option<DateTime<Utc>>,
}
#[derive(Debug, Clone)]
pub struct EnvironmentView {
    pub name: String,
    pub public_id: String,
    pub previous_public_id: Option<PreviousPublicId>,
    pub hostname_filter_enabled: bool,
}
#[derive(Debug, Clone)]
pub struct PreviousPublicId {
    pub public_id: String,
    pub valid_until: DateTime<Utc>,
}
#[derive(Debug, Clone)]
pub struct ActorRef {
    pub id: Uuid,
    pub name: Option<String>,
    pub user_deleted: bool,
}
#[derive(Debug, Clone)]
pub struct SettingsView {
    pub config_version: i32,
    pub domains: Vec<String>,
    pub path_templates: Vec<String>,
    pub property_policy: String,
    pub property_denylist: Vec<String>,
    pub property_allowlist: Vec<String>,
    pub blocked_event_names: Vec<String>,
    pub updated_at: DateTime<Utc>,
    pub updated_by: Option<ActorRef>,
}

#[derive(Debug, Clone, Default)]
pub struct ProjectPatch {
    pub name: Option<String>,
    pub timezone: Option<String>,
    pub primary_goal_id: Option<Option<Uuid>>,
}
impl ProjectPatch {
    fn validate(&self) -> Result<(), ProjectError> {
        metrilark_control::project::validate_project_patch(
            self.name.as_deref(),
            self.timezone.as_deref(),
            self.primary_goal_id.is_some(),
            self.primary_goal_id.flatten().is_some(),
        )
        .map_err(Into::into)
    }
}

pub use backend_keys::{BackendKeyCreated, BackendKeyView};
pub use diagnostic_tokens::{DiagnosticTokenCreated, DiagnosticTokenView};
pub use diagnostics::{
    DiagnosticTokenRow, DiagnosticsCpSnapshot, IngestLastRow, OutcomeHourRow, SdkSeenStorageRow,
};
pub use event_names::EventNameRow;
pub use funnels::{FunnelPatch, FunnelView};
pub use goals::GoalView;
pub use metrilark_control::backend_key::Input as BackendKeyInput;
pub use metrilark_control::diagnostic_token::Input as DiagnosticTokenInput;
pub use metrilark_control::goal::{FunnelInput, GoalInput};
pub use portfolio::{PortfolioContext, PortfolioProjectRow};
pub use property_key_list::{
    LISTED_PROPERTY_KEYS, LIVE_PROPERTY_KEYS, PropertyKeyListing, PropertyKeyRow,
};
pub use report::{DataGapRow, ProjectReportContext, RegistryKeyRow};
pub use report_reader::{ExportReader, ReportReader};

pub use deletion::{ProjectDeletionView, PropertyDeletionView};

impl PgProjects {
    /// Supply the address-budget key for atomic deletion notifications.
    pub fn with_deletion_notifications(
        self,
        keys: std::sync::Arc<metrilark_identity::SessionKeys>,
    ) -> Self {
        Self {
            deletion_keys: Some(keys),
            ..self
        }
    }
}
