use crate::error::ApiError;
use axum::http::StatusCode;
use metrilark_storage::projects::ProjectError;
use serde_json::json;

impl From<ProjectError> for ApiError {
    fn from(error: ProjectError) -> Self {
        match error {
            ProjectError::Unavailable => Self::unavailable(),
            ProjectError::Unauthorized => Self::new(StatusCode::UNAUTHORIZED, "unauthorized"),
            ProjectError::Denied(denial) => denial.into(),
            ProjectError::NotFound => Self::new(StatusCode::NOT_FOUND, "not_found"),
            ProjectError::ProjectDeleting => Self::new(StatusCode::CONFLICT, "project_deleting"),
            ProjectError::ReauthenticationRequired => {
                Self::new(StatusCode::FORBIDDEN, "reauth_required")
            }
            ProjectError::LimitExceeded => Self::new(StatusCode::CONFLICT, "limit_exceeded"),
            ProjectError::AlreadyExists => Self::new(StatusCode::CONFLICT, "already_exists"),
            ProjectError::RateLimited { retry_after, scope } => Self {
                retry: Some(retry_after.clamp(1, 86_400)),
                scope: Some(scope),
                ..Self::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited")
            },
            ProjectError::PreconditionRequired => {
                Self::new(StatusCode::PRECONDITION_REQUIRED, "precondition_required")
            }
            ProjectError::VersionConflict => {
                Self::new(StatusCode::PRECONDITION_FAILED, "version_conflict")
            }
            ProjectError::InvalidState => Self::new(StatusCode::CONFLICT, "invalid_state"),
            ProjectError::InvalidLifecycleState => {
                Self::new(StatusCode::CONFLICT, "invalid_lifecycle_state")
            }
            ProjectError::DeletionNotCancellable => {
                Self::new(StatusCode::CONFLICT, "deletion_not_cancellable")
            }
            ProjectError::DeletionRateLimited { retry_after } => Self {
                retry: Some(retry_after.clamp(1, 86_400)),
                ..Self::new(StatusCode::TOO_MANY_REQUESTS, "deletion_rate_limited")
            },
            ProjectError::CopyUnavailable | ProjectError::LockTimeout => Self {
                retry: Some(5),
                ..Self::new(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable")
            },
            ProjectError::ReportsRestoring => Self {
                retry: Some(1),
                ..Self::new(StatusCode::SERVICE_UNAVAILABLE, "reports_restoring")
            },
            ProjectError::Validation { path, code } => Self {
                details: Some(json!({"fields":[{"path":path,"code":code}]})),
                ..Self::new(StatusCode::UNPROCESSABLE_ENTITY, "validation_failed")
            },
        }
    }
}
