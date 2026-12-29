//! The member's own read-only API tokens in one organization (ADR-0013).
use super::Scoped;
use crate::{dto, error::ApiError};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_control::read_token::Input;
use metrilark_storage::tenancy::ReadTokenView;
use serde::Deserialize;
use serde_json::{Value, json};

pub async fn list(request: &Scoped<'_>) -> Result<Response, ApiError> {
    let tokens = request
        .app
        .tenancy
        .read_tokens(request.organization, request.session.view.user.id)
        .await?;
    Ok(Json(json!({"items": tokens.iter().map(view).collect::<Vec<_>>()})).into_response())
}

/// The secret is in this answer only; the database keeps its hash.
pub async fn create(request: &Scoped<'_>, body: &[u8]) -> Result<Response, ApiError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        name: String,
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
    }
    let body: Body = dto::parse(body)?;
    let input = Input {
        name: body.name,
        expires_at: body.expires_at,
    };
    let created = request
        .app
        .tenancy
        .create_read_token(
            &request.session.digest,
            request.rule,
            request.organization,
            &input,
        )
        .await?;
    let answer = json!({"token": view(&created.token), "secret": created.secret});
    Ok((StatusCode::CREATED, Json(answer)).into_response())
}

pub async fn revoke(request: &Scoped<'_>, path: &str) -> Result<Response, ApiError> {
    let token = path
        .split('/')
        .nth(6)
        .and_then(|segment| dto::parse_id("rtk", segment))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))?;
    request
        .app
        .tenancy
        .revoke_read_token(
            &request.session.digest,
            request.rule,
            request.organization,
            token,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

fn view(token: &ReadTokenView) -> Value {
    json!({
        "id": dto::typeid("rtk", token.id),
        "name": token.name,
        "display_prefix": token.display_prefix,
        "created_at": token.created_at,
        "expires_at": token.expires_at,
        "last_used_at": token.last_used_at,
        "revoked_at": token.revoked_at,
    })
}
