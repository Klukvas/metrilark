//! Invitations as an owner sees them: list, create, revoke, resend.
use super::{Scoped, views};
use crate::{dto, error::ApiError};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_control::authz::Role;
use metrilark_identity::EmailForms;
use serde::Deserialize;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InvitationInput {
    email: String,
    role: String,
}

/// The `{invitation_id}` of the path: a malformed id names no invitation here.
fn target(request: &Scoped<'_>) -> Result<Uuid, ApiError> {
    request
        .invitation
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))
}

pub async fn list(request: &Scoped<'_>) -> Result<Response, ApiError> {
    let list = request
        .app
        .tenancy
        .invitations(request.organization)
        .await?;
    Ok(Json(views::invitations(&list)).into_response())
}

pub async fn create(request: &Scoped<'_>, body: &[u8]) -> Result<Response, ApiError> {
    let input: InvitationInput = dto::parse(body)?;
    let email = EmailForms::parse(&input.email)?;
    let role = Role::parse(&input.role).ok_or_else(|| ApiError::field("/role", "invalid"))?;
    let app = request.app;
    let invitation = app
        .tenancy
        .create_invitation(
            &request.session.digest,
            request.rule,
            request.organization,
            &email,
            role,
            app.plan.as_ref(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(views::invitation(&invitation))).into_response())
}

pub async fn revoke(request: &Scoped<'_>) -> Result<Response, ApiError> {
    let invitation = target(request)?;
    request
        .app
        .tenancy
        .revoke_invitation(
            &request.session.digest,
            request.rule,
            request.organization,
            invitation,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub async fn resend(request: &Scoped<'_>) -> Result<Response, ApiError> {
    let invitation = target(request)?;
    let app = request.app;
    let view = app
        .tenancy
        .resend_invitation(
            &request.session.digest,
            request.rule,
            request.organization,
            invitation,
            app.plan.as_ref(),
        )
        .await?;
    Ok((StatusCode::ACCEPTED, Json(views::invitation(&view))).into_response())
}
