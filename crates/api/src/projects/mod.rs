//! Project control operations for part A of ticket 1-06.
mod deletion;
mod diagnostics;
mod error;
mod event_names;
mod funnels;
mod goals;
mod input;
mod keys;
mod property_keys;
mod step_match;
pub(crate) mod views;

#[cfg(all(test, feature = "test-hooks"))]
mod event_names_http_tests;
#[cfg(all(test, feature = "test-hooks"))]
mod goals_http_tests;
#[cfg(all(test, feature = "test-hooks"))]
mod property_keys_http_tests;
use crate::{
    authz, dto,
    error::ApiError,
    http::{App, Session},
};
use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;

pub fn is_operation(name: &str) -> bool {
    matches!(
        name,
        "requestProjectDeletion"
            | "getProjectDeletion"
            | "cancelProjectDeletion"
            | "requestPropertyDeletion"
            | "getPropertyDeletion"
            | "listBackendKeys"
            | "createBackendKey"
            | "revokeBackendKey"
            | "createDiagnosticToken"
            | "getDiagnostics"
            | "listProjects"
            | "createProject"
            | "getProject"
            | "updateProject"
            | "listEnvironments"
            | "getEnvironment"
            | "updateEnvironment"
            | "rotatePublicId"
            | "getProjectSettings"
            | "updateProjectSettings"
            | "listGoals"
            | "createGoal"
            | "updateGoal"
            | "deleteGoal"
            | "listFunnels"
            | "createFunnel"
            | "getFunnel"
            | "updateFunnel"
            | "deleteFunnel"
            | "listEventNames"
            | "listPropertyKeys"
    )
}

pub async fn run(
    app: &App,
    name: &str,
    session: &Session,
    path: &str,
    query: &str,
    body: &[u8],
    if_match: Option<&str>,
) -> Result<Response, ApiError> {
    let rule = authz::rule(name)?;
    let scope = authz::Scope::parse(path);
    let org = authz::admit(&app.tenancy, rule, session, scope).await?.0;
    let repository = app
        .auth
        .projects()
        .with_deletion_notifications(app.keys.clone());
    let digest = &session.digest;
    match name {
        "listProjects" => {
            let projects = repository.list_projects(digest, rule, org).await?;
            return Ok(Json(
                json!({"items":projects.iter().map(views::project).collect::<Vec<_>>()}),
            )
            .into_response());
        }
        "createProject" => {
            let input = input::project(body)?;
            let project = repository
                .create_project(digest, rule, org, &input, app.plan.as_ref())
                .await?;
            return Ok((StatusCode::CREATED, Json(views::project(&project))).into_response());
        }
        _ => {}
    }
    let segments: Vec<_> = path.split('/').collect();
    let project = segments
        .get(6)
        .and_then(|p| dto::parse_id("prj", p))
        .ok_or_else(not_found)?;
    if deletion::is_operation(name) {
        return deletion::run(
            app,
            &Scoped {
                repository,
                session,
                rule,
                org,
                project,
            },
            name,
            &segments,
            body,
        )
        .await;
    }
    // Object ownership/state precedes body and preconditions; writes repeat
    // this admission inside their transaction to close membership races.
    let current = repository.get_project(digest, rule, org, project).await?;
    let request = Scoped {
        repository,
        session,
        rule,
        org,
        project,
    };
    if matches!(
        name,
        "listBackendKeys" | "createBackendKey" | "revokeBackendKey"
    ) {
        return keys::run(&request, name, &segments, query, body).await;
    }
    if name == "createDiagnosticToken" {
        return diagnostics::create(&request, body).await;
    }
    if name == "getDiagnostics" {
        return diagnostics::get(app, &request, query).await;
    }
    if matches!(
        name,
        "listGoals" | "createGoal" | "updateGoal" | "deleteGoal"
    ) {
        return goals::run(&request, name, &segments, body).await;
    }
    if matches!(
        name,
        "listFunnels" | "createFunnel" | "getFunnel" | "updateFunnel" | "deleteFunnel"
    ) {
        return funnels::run(&request, name, &segments, body).await;
    }
    if name == "listEventNames" {
        return event_names::list(&request).await;
    }
    if name == "listPropertyKeys" {
        return property_keys::list(&request, query).await;
    }
    resource(&request, name, current, &segments, body, if_match).await
}

struct Scoped<'a> {
    repository: metrilark_storage::projects::PgProjects,
    session: &'a Session,
    rule: &'static metrilark_control::authz::Rule,
    org: uuid::Uuid,
    project: uuid::Uuid,
}

async fn resource(
    request: &Scoped<'_>,
    name: &str,
    current: metrilark_storage::projects::ProjectView,
    segments: &[&str],
    body: &[u8],
    if_match: Option<&str>,
) -> Result<Response, ApiError> {
    let Scoped {
        repository,
        session,
        rule,
        org,
        project,
    } = request;
    let digest = &session.digest;
    match name {
        "getProject" => Ok(Json(views::project(&current)).into_response()),
        "updateProject" => Ok(Json(views::project(
            &repository
                .update_project(digest, rule, *org, *project, &input::patch(body)?)
                .await?,
        ))
        .into_response()),
        "listEnvironments" => {
            let environments = repository
                .list_environments(digest, rule, *org, *project)
                .await?;
            Ok(Json(
                json!({"items":environments.iter().map(views::environment).collect::<Vec<_>>()}),
            )
            .into_response())
        }
        "getProjectSettings" => settings_response(
            repository
                .get_project_settings(digest, rule, *org, *project)
                .await?,
        ),
        "updateProjectSettings" => {
            let version = input::version(if_match)?;
            let before = repository
                .get_project_settings(digest, rule, *org, *project)
                .await?;
            if version != before.config_version {
                return Err(ApiError::new(
                    StatusCode::PRECONDITION_FAILED,
                    "version_conflict",
                ));
            }
            let patch = input::settings(body)?;
            settings_response(
                repository
                    .update_project_settings(digest, rule, *org, *project, Some(version), &patch)
                    .await?,
            )
        }
        _ => environment(request, name, segments, body).await,
    }
}

async fn environment(
    request: &Scoped<'_>,
    name: &str,
    segments: &[&str],
    body: &[u8],
) -> Result<Response, ApiError> {
    let Scoped {
        repository,
        session,
        rule,
        org,
        project,
    } = request;
    let digest = &session.digest;
    let environment = segments
        .get(8)
        .copied()
        .filter(|v| matches!(*v, "production" | "staging"))
        .ok_or_else(not_found)?;
    let current = repository
        .get_environment(digest, rule, *org, *project, environment)
        .await?;
    let view = match name {
        "getEnvironment" => current,
        "updateEnvironment" => {
            repository
                .update_environment(
                    digest,
                    rule,
                    *org,
                    *project,
                    environment,
                    input::environment(body)?,
                )
                .await?
        }
        "rotatePublicId" => {
            repository
                .rotate_public_id(digest, rule, *org, *project, environment)
                .await?
        }
        _ => return Err(not_found()),
    };
    Ok(Json(views::environment(&view)).into_response())
}

fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "not_found")
}
fn settings_response(
    view: metrilark_storage::projects::SettingsView,
) -> Result<Response, ApiError> {
    let mut response = Json(views::settings(&view)).into_response();
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{}\"", view.config_version))
            .map_err(|_| ApiError::unavailable())?,
    );
    Ok(response)
}
