use super::{Scoped, views};
use crate::{dto, error::ApiError, http::App, http::Session};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_control::name::{self, NameError};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrganizationInput {
    name: String,
}

/// OpenAPI `OrganizationInput`, then NFKC and the anti-phishing character rules.
fn organization_name(body: &[u8]) -> Result<String, ApiError> {
    let input: OrganizationInput = dto::parse(body)?;
    name::organization_name(&input.name).map_err(|error| match error {
        NameError::ForbiddenChars => ApiError::field("/name", "name_forbidden_chars"),
        NameError::Length if input.name.is_empty() => ApiError::field("/name", "too_short"),
        NameError::Length => ApiError::field("/name", "too_long"),
    })
}

pub async fn list(app: &App, session: &Session) -> Result<Response, ApiError> {
    let items = app.tenancy.organizations(session.view.user.id).await?;
    let items: Vec<_> = items.iter().map(views::summary).collect();
    Ok(Json(json!({"items": items})).into_response())
}

pub async fn create(app: &App, session: &Session, body: &[u8]) -> Result<Response, ApiError> {
    let name = organization_name(body)?;
    let org = app
        .tenancy
        .create_organization(&session.digest, &name, app.plan.as_ref())
        .await?;
    Ok((StatusCode::CREATED, Json(views::organization(&org))).into_response())
}

pub async fn get(request: &Scoped<'_>) -> Result<Response, ApiError> {
    let org = request
        .app
        .tenancy
        .organization(request.organization)
        .await?;
    Ok(Json(views::organization(&org)).into_response())
}

pub async fn rename(request: &Scoped<'_>, body: &[u8]) -> Result<Response, ApiError> {
    let name = organization_name(body)?;
    let org = request
        .app
        .tenancy
        .rename_organization(
            &request.session.digest,
            request.rule,
            request.organization,
            &name,
        )
        .await?;
    Ok(Json(views::organization(&org)).into_response())
}
