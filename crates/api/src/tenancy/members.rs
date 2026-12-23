use super::{Scoped, views};
use crate::{dto, error::ApiError};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_control::authz::Role;
use serde::Deserialize;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberRolePatch {
    role: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransferOwnershipRequest {
    user_id: String,
    #[serde(default)]
    keep_owner_role: bool,
}

/// The `{user_id}` of the path: a malformed id names nobody in this organization.
fn target(request: &Scoped<'_>) -> Result<Uuid, ApiError> {
    request
        .target
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))
}

pub async fn list(request: &Scoped<'_>) -> Result<Response, ApiError> {
    let members = request.app.tenancy.members(request.organization).await?;
    Ok(Json(views::members(&members)).into_response())
}

pub async fn change_role(request: &Scoped<'_>, body: &[u8]) -> Result<Response, ApiError> {
    let patch: MemberRolePatch = dto::parse(body)?;
    let role = Role::parse(&patch.role).ok_or_else(|| ApiError::field("/role", "invalid"))?;
    let user = target(request)?;
    let member = request
        .app
        .tenancy
        .change_role(
            &request.session.digest,
            request.rule,
            request.organization,
            user,
            role,
        )
        .await?;
    Ok(Json(views::member(&member)).into_response())
}

pub async fn remove(request: &Scoped<'_>) -> Result<Response, ApiError> {
    let user = target(request)?;
    request
        .app
        .tenancy
        .remove_member(
            &request.session.digest,
            request.rule,
            request.organization,
            user,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub async fn transfer(request: &Scoped<'_>, body: &[u8]) -> Result<Response, ApiError> {
    let input: TransferOwnershipRequest = dto::parse(body)?;
    let user = dto::parse_id("usr", &input.user_id)
        .ok_or_else(|| ApiError::field("/user_id", "invalid_format"))?;
    let members = request
        .app
        .tenancy
        .transfer_ownership(
            &request.session.digest,
            request.rule,
            request.organization,
            user,
            input.keep_owner_role,
        )
        .await?;
    Ok(Json(views::members(&members)).into_response())
}
