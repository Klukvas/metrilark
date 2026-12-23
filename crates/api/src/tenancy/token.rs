//! The invited side, by token: `lookupInvitation` and `acceptInvitation`
//! (ADR-0003 п. 9). Both are anonymous auth routes; with a session cookie the
//! CSRF token is checked first, as on every unsafe request (`http::prepare`).
use super::views;
use crate::{
    dto,
    error::ApiError,
    http::{App, Session, set_cookie},
};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_identity::{RawToken, SecretString, SessionDigest};
use metrilark_storage::auth::{NewSession, SessionView};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AcceptInput {
    token: String,
    password: Option<String>,
    name: Option<String>,
}

fn token(raw: &str) -> Result<RawToken, ApiError> {
    RawToken::parse(raw).map_err(|_| ApiError::token())
}

/// OpenAPI `CurrentSession`, organizations included: the same body as `getSession`.
pub async fn current_session(
    app: &App,
    view: &SessionView,
    digest: &SessionDigest,
) -> Result<Value, ApiError> {
    let organizations = app.tenancy.organizations(view.user.id).await?;
    let mut body = dto::session(view, digest, &app.keys);
    body["organizations"] = organizations.iter().map(views::summary).collect();
    Ok(body)
}

/// Unknown, used, expired and revoked tokens, closed invitations and held
/// addresses all answer the same 422 `token_invalid`.
pub async fn lookup(app: &App, body: &[u8]) -> Result<Response, ApiError> {
    let input: dto::Token = dto::parse(body)?;
    let token = token(&input.token)?;
    let found = app.tenancy.lookup_invitation(&token.digest()).await?;
    Ok(Json(views::lookup(&found)).into_response())
}

pub async fn accept(
    app: &App,
    session: Option<&Session>,
    body: &[u8],
    device: String,
) -> Result<Response, ApiError> {
    let input: AcceptInput = dto::parse(body)?;
    let token = token(&input.token)?;
    match session {
        Some(session) => accept_signed_in(app, session, &token, input.password.is_some()).await,
        None => accept_new(app, &token, input, device).await,
    }
}

/// The signed-in user joins; their own session stays and its body is returned.
async fn accept_signed_in(
    app: &App,
    session: &Session,
    token: &RawToken,
    password_sent: bool,
) -> Result<Response, ApiError> {
    if password_sent {
        return Err(ApiError::field("/password", "not_allowed"));
    }
    app.tenancy
        .accept_invitation(&token.digest(), &session.digest)
        .await?;
    let view = app
        .auth
        .session(&session.digest, false)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    Ok(Json(current_session(app, &view, &session.digest).await?).into_response())
}

/// ADR-0003 п. 9 order: the token is checked without being spent, then the
/// password policy, then Argon2, then one transaction spends it. An existing
/// account never gets its password set this way: 409 `login_required`.
async fn accept_new(
    app: &App,
    token: &RawToken,
    input: AcceptInput,
    device: String,
) -> Result<Response, ApiError> {
    let password = input
        .password
        .ok_or_else(|| ApiError::field("/password", "required"))?;
    let name = input.name.as_deref();
    if name
        .is_some_and(|s| s.is_empty() || s.chars().count() > 100 || s.chars().any(char::is_control))
    {
        return Err(ApiError::field("/name", "invalid"));
    }
    let found = app.tenancy.lookup_invitation(&token.digest()).await?;
    if found.account_exists {
        return Err(ApiError::new(StatusCode::CONFLICT, "login_required"));
    }
    let stored = app
        .passwords
        .hash_new(&SecretString::from(password), &found.email)
        .await?;
    let raw = RawToken::generate().map_err(|_| ApiError::unavailable())?;
    let new = NewSession {
        digest: raw.session_digest(),
        device_label: device,
    };
    let view = app
        .tenancy
        .accept_invitation_new(&token.digest(), &stored, name, &new)
        .await?;
    let mut response = Json(current_session(app, &view, &new.digest).await?).into_response();
    set_cookie(&mut response, &raw, &view);
    Ok(response)
}
