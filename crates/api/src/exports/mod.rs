//! Export routes of ticket 4-06: `createExport`, `listExports`, `getExport`
//! (S9) and `downloadExport` (S12). Every one passes `authz::admit` before
//! its handler; the storage transaction repeats the admission under its own
//! locks. A job and its file are seen only by their creator.
mod create;
pub mod download;
mod file_stream;
pub mod job;
mod ranges;
mod read;
pub mod routes;
pub mod runner;
mod views;

#[cfg(all(test, feature = "test-hooks"))]
mod download_tests;
#[cfg(all(test, feature = "test-hooks"))]
mod http_tests;
#[cfg(all(test, feature = "test-hooks"))]
mod janitor_tests;
#[cfg(all(test, feature = "test-hooks"))]
mod job_tests;
#[cfg(all(test, feature = "test-hooks"))]
mod source_tests;

pub use ranges::Conditions;
pub use routes::EXPORT_OPERATIONS;

use crate::{
    authz::{self, Scope},
    error::ApiError,
    http::{App, Session},
};
use axum::{http::StatusCode, response::Response};
use metrilark_storage::export::{ExportError, STORAGE_RETRY_SECS};

pub fn is_operation(name: &str) -> bool {
    EXPORT_OPERATIONS.iter().any(|op| op.name == name)
}

pub async fn run(
    app: &App,
    name: &str,
    session: &Session,
    path: &str,
    query: &str,
    body: &[u8],
    conditions: &Conditions,
) -> Result<Response, ApiError> {
    let rule = authz::rule(name)?;
    let (organization, _) = authz::admit(&app.tenancy, rule, session, Scope::parse(path)).await?;
    let call = read::Call {
        app,
        session,
        rule,
        organization,
    };
    match name {
        create::OPERATION => create::create(&call, path, body).await,
        "listExports" => read::list(&call, query).await,
        "getExport" => read::get(&call, path).await,
        download::OPERATION => download::download(&call, path, conditions).await,
        _ => Err(ApiError::new(StatusCode::NOT_FOUND, "not_found")),
    }
}

impl From<ExportError> for ApiError {
    fn from(error: ExportError) -> Self {
        match error {
            ExportError::Project(error) => error.into(),
            ExportError::StorageBudget => Self {
                retry: Some(STORAGE_RETRY_SECS),
                ..Self::new(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable")
            },
            ExportError::NotReady => Self::new(StatusCode::CONFLICT, "export_not_ready"),
            ExportError::Expired => Self::new(StatusCode::GONE, "export_expired"),
            ExportError::Damaged => Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
        }
    }
}
