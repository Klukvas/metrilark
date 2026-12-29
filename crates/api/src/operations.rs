use crate::{
    bearer::Caller,
    dto,
    error::ApiError,
    http::{App, Session, clear_cookie, client_ip, set_cookie},
    passwords::failures::FailureWrites,
};
use axum::{
    Json,
    body::{Body, Bytes, to_bytes},
    extract::Request,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_identity::{EmailForms, RawToken, SecretString};
use metrilark_storage::{
    auth::{AuthError, NewSession, TokenKind},
    tenancy::ReadToken,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{future::Future, net::IpAddr};

const AUTH_BODY_LIMIT: usize = 16_384;
const SETTINGS_BODY_LIMIT: usize = 65_536;

/// Project settings and provider webhooks (`limits::WEBHOOK_BODY_MAX_BYTES`,
/// asserted equal in billing::webhook) take 64 KiB; everything else 16 KiB.
pub(crate) fn body_limit(name: &str) -> usize {
    if matches!(name, "updateProjectSettings" | "receiveBillingWebhook") {
        SETTINGS_BODY_LIMIT
    } else {
        AUTH_BODY_LIMIT
    }
}

pub(crate) fn declared_length(headers: &axum::http::HeaderMap) -> Option<u64> {
    headers
        .get(axum::http::header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

/// The byte budget is a transport boundary, before JSON and field validation.
/// `size_bytes` logs only the declared Content-Length, never body/header values.
pub(crate) async fn read_body(
    body: Body,
    limit: usize,
    declared_length: Option<u64>,
    request_id: Option<&str>,
) -> Result<Bytes, ApiError> {
    let result = if declared_length.is_some_and(|length| length > limit as u64) {
        Err(ApiError::payload_too_large())
    } else {
        to_bytes(body, limit).await.map_err(body_error)
    };
    if let Err(error) = &result {
        tracing::warn!(target: "metrilark_api::http", code = error.code, request_id, size_bytes = declared_length, "request completed");
    }
    result
}

fn body_error(error: axum::Error) -> ApiError {
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(&error);
    while let Some(error) = cause {
        if error.is::<http_body_util::LengthLimitError>() {
            return ApiError::payload_too_large();
        }
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::TimedOut)
        {
            return ApiError::new(StatusCode::REQUEST_TIMEOUT, "request_timeout");
        }
        cause = error.source();
    }
    ApiError::new(StatusCode::BAD_REQUEST, "invalid_payload")
}

pub async fn run(app: &App, name: &str, request: Request) -> Result<Response, ApiError> {
    if name == super::billing::webhook::OPERATION {
        return super::billing::webhook::receive(app, request).await;
    }
    let session = request.extensions().get::<Session>().cloned();
    let token = request.extensions().get::<ReadToken>().cloned();
    let ip = client_ip(app, &request);
    let query = request.uri().query().unwrap_or_default().to_owned();
    let path = request.uri().path().to_owned();
    let ua = request
        .headers()
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let device = app
        .devices
        .parse(&SecretString::from(ua))
        .as_str()
        .to_owned();
    let if_match = request
        .headers()
        .get_all("if-match")
        .iter()
        .map(|v| v.to_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join(",");
    let if_match = request
        .headers()
        .contains_key("if-match")
        .then_some(if_match);
    let declared_length = declared_length(request.headers());
    let idempotency_key = super::billing::checkout::KeyHeader::read(request.headers());
    let conditions = super::exports::Conditions::read(request.headers());
    let request_id = request
        .extensions()
        .get::<crate::http::RequestId>()
        .map(|id| id.0.clone());
    let flow_cookie = crate::http::cookie_value(request.headers(), crate::http::FLOW_COOKIE)
        .map(SecretString::from);
    let body = read_body(
        request.into_body(),
        body_limit(name),
        declared_length,
        request_id.as_deref(),
    )
    .await?;
    if super::projects::reads::is_operation(name) {
        let caller = caller(&session, &token)?;
        return super::projects::reads::run(app, name, caller, &path).await;
    }
    if super::projects::is_operation(name) {
        return super::projects::run(
            app,
            name,
            required(&session)?,
            &path,
            &query,
            &body,
            if_match.as_deref(),
        )
        .await;
    }
    if super::reports::is_operation(name) {
        return super::reports::run(app, name, caller(&session, &token)?, &path, &query).await;
    }
    if super::exports::is_operation(name) {
        return super::exports::run(
            app,
            name,
            required(&session)?,
            &path,
            &query,
            &body,
            &conditions,
        )
        .await;
    }
    if super::billing::is_operation(name) {
        return super::billing::run(
            app,
            name,
            required(&session)?,
            &path,
            &query,
            &body,
            &idempotency_key,
        )
        .await;
    }
    match name {
        "login" => {
            super::passwords::login(app, ip, &body, device, session.as_ref().map(|s| &s.digest))
                .await
        }
        "reauthenticate" => super::passwords::reauth(app, required(&session)?, ip, &body).await,
        "confirmRegistration" | "confirmRecovery" => {
            super::passwords::confirm(app, name, &body, device).await
        }
        "changePassword" => super::passwords::change(app, required(&session)?, &body, device).await,
        "requestRecovery" => super::passwords::recovery(app, ip, &body).await,
        "register" => register(app, ip, &body).await,
        "getAuthMethods" => Ok(super::google::methods(app)),
        "startGoogle" | "completeGoogle" => {
            let sender = super::google::Sender {
                ip,
                session: session.as_ref(),
                device,
                flow_cookie,
                request_id,
            };
            if name == "startGoogle" {
                super::google::start(app, &sender, &body).await
            } else {
                super::google::complete(app, &sender, &body).await
            }
        }
        "lookupInvitation" => super::tenancy::token::lookup(app, &body).await,
        "acceptInvitation" => {
            super::tenancy::token::accept(app, session.as_ref(), &body, device).await
        }
        "confirmEmailChange" => {
            let input: dto::Token = dto::parse(&body)?;
            let token = RawToken::parse(&input.token).map_err(|_| ApiError::token())?;
            let email = app
                .auth
                .preflight(&token.digest(), TokenKind::EmailChange)
                .await?
                .ok_or_else(ApiError::token)?;
            let raw = RawToken::generate().map_err(|_| ApiError::unavailable())?;
            let new = NewSession {
                digest: raw.session_digest(),
                device_label: device,
            };
            let view = app
                .auth
                .confirm_email_change(
                    &token.digest(),
                    session.as_ref().map(|s| &s.digest),
                    &new,
                    app.keys.limit_mac(email.limit()),
                )
                .await?;
            let mut response = StatusCode::NO_CONTENT.into_response();
            if let Some(view) = view {
                set_cookie(&mut response, &raw, &view);
            }
            Ok(response)
        }
        _ => authenticated(app, name, required(&session)?, &body, &query, &path).await,
    }
}
/// Only address-independent work stays on the response path: parsing, the
/// per-prefix mail budget (it answers 429 by IP, never by address) and the
/// writability probe. The transaction, whose length depends on the address
/// class, runs in the registration pool after the 202 (SEC-12).
async fn register(app: &App, ip: IpAddr, body: &[u8]) -> Result<Response, ApiError> {
    let input: dto::Email = dto::parse(body)?;
    submit_registration(app, ip, EmailForms::parse(&input.email)?).await?;
    Ok(accepted())
}

/// Also the end of a Google sign-in whose mailbox Google does not vouch for.
pub(crate) async fn submit_registration(
    app: &App,
    ip: IpAddr,
    email: EmailForms,
) -> Result<(), ApiError> {
    app.rates.check_mail(ip)?;
    app.auth.ensure_writable().await?;
    let mac = app.keys.limit_mac(email.limit());
    let auth = app.auth.clone();
    // A response collector must not include the background transaction's phases.
    #[cfg(feature = "test-hooks")]
    let auth = auth.with_timing(Default::default());
    admit_registration(&app.registration_writes, async move {
        auth.registration(&email, mac).await
    })
}

/// Overflow and shutdown answer the same 503 whatever the address, without
/// polling the rejected transaction.
fn admit_registration(
    writes: &FailureWrites,
    write: impl Future<Output = Result<(), AuthError>> + Send + 'static,
) -> Result<(), ApiError> {
    writes
        .try_submit(write)
        .map_err(|()| ApiError::unavailable())
}
/// `http::policy` sets a token only on the operations open to one, and never
/// beside a session.
fn caller<'a>(
    session: &'a Option<Session>,
    token: &'a Option<ReadToken>,
) -> Result<Caller<'a>, ApiError> {
    match token {
        Some(token) => Ok(Caller::Token(token)),
        None => required(session).map(Caller::Session),
    }
}
fn required(session: &Option<Session>) -> Result<&Session, ApiError> {
    session
        .as_ref()
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized"))
}
async fn authenticated(
    app: &App,
    name: &str,
    session: &Session,
    body: &[u8],
    query: &str,
    path: &str,
) -> Result<Response, ApiError> {
    match name {
        "getSession" => {
            let body =
                super::tenancy::token::current_session(app, &session.view, &session.digest).await?;
            Ok(Json(body).into_response())
        }
        "getMe" => Ok(Json(dto::user(&session.view.user)).into_response()),
        "updateMe" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Patch {
                name: Value,
            }
            let patch: Patch = dto::parse(body)?;
            let name = match &patch.name {
                Value::Null => None,
                Value::String(s) if (1..=100).contains(&s.chars().count()) => Some(s.as_str()),
                _ => return Err(ApiError::field("/name", "invalid")),
            };
            Ok(Json(dto::user(
                &app.auth.update_name(&session.digest, name).await?,
            ))
            .into_response())
        }
        "deleteMe" => {
            app.tenancy.delete_account(&session.digest).await?;
            let mut response = StatusCode::NO_CONTENT.into_response();
            clear_cookie(&mut response);
            Ok(response)
        }
        "logout" => {
            app.auth.logout(&session.digest).await?;
            let mut response = StatusCode::NO_CONTENT.into_response();
            clear_cookie(&mut response);
            Ok(response)
        }
        "requestEmailChange" => {
            let input: dto::Email = dto::parse(body)?;
            let email = EmailForms::parse(&input.email)?;
            app.auth.ensure_writable().await?;
            app.auth
                .request_email_change(&session.digest, &email, app.keys.limit_mac(email.limit()))
                .await?;
            Ok(accepted())
        }
        "cancelEmailChange" => {
            app.auth.cancel_email_change(&session.digest).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        "listMySessions" => {
            let sessions = app.auth.sessions(&session.digest).await?;
            let items=sessions.into_iter().map(|s|json!({"id":dto::typeid("ses",s.public_id),"device_label":s.device_label,"created_at":s.created_at,"last_active_on":s.last_active_on,"current":s.current})).collect::<Vec<_>>();
            Ok(Json(json!({"items":items})).into_response())
        }
        "revokeMySession" => {
            let raw = path.rsplit('/').next().unwrap_or_default();
            let id = dto::parse_id("ses", raw)
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))?;
            app.auth.revoke_session(&session.digest, id).await?;
            let mut response = StatusCode::NO_CONTENT.into_response();
            if id == session.view.public_id {
                clear_cookie(&mut response);
            }
            Ok(response)
        }
        "revokeOtherSessions" => {
            app.auth.revoke_others(&session.digest).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        "listMySecurityEvents" => events(app, session, query).await,
        "getMySignInMethods" => super::google::my_methods(app, session).await,
        "disconnectGoogle" => super::google::disconnect(app, session).await,
        _ => super::tenancy::run(app, name, session, path, query, body).await,
    }
}
async fn events(app: &App, session: &Session, query: &str) -> Result<Response, ApiError> {
    let (cursor, limit) = dto::page(query)?;
    let cursor = cursor
        .as_deref()
        .map(|s| {
            dto::decode_cursor(s, session.view.user.id, &app.keys)
                .ok_or_else(|| ApiError::field("/cursor", "invalid"))
        })
        .transpose()?;
    let mut events = app
        .auth
        .security_events(&session.digest, cursor, limit + 1)
        .await?;
    let more = events.len() > limit as usize;
    events.truncate(limit as usize);
    let next = if more {
        events
            .last()
            .map(|e| dto::cursor(session.view.user.id, e.at, e.id, &app.keys))
    } else {
        None
    };
    let items=events.into_iter().map(|e|json!({"id":e.id.to_string(),"at":e.at,"kind":e.kind,"device_label":e.device_label,"count":e.count,"first_at":e.first_at,"last_at":e.last_at})).collect::<Vec<_>>();
    Ok(Json(json!({"items":items,"next_cursor":next})).into_response())
}

/// The neutral 202 body is identical whether or not the address exists (enumeration defence).
fn accepted() -> Response {
    (StatusCode::ACCEPTED, Json(json!({"status": "accepted"}))).into_response()
}

#[cfg(test)]
mod registration_admission_tests {
    use super::*;

    #[tokio::test]
    async fn full_registration_pool_answers_one_503_for_every_address_without_polling() {
        let writes = FailureWrites::registration();
        let mut releases = Vec::new();
        for _ in 0..crate::passwords::failures::FAILURE_WRITE_LIMIT {
            let (release, blocked) = tokio::sync::oneshot::channel::<()>();
            releases.push(release);
            admit_registration(&writes, async move {
                let _ = blocked.await;
                Ok(())
            })
            .expect("occupy a registration slot");
        }
        let rejected: Vec<_> = ["new", "existing", "held", "exhausted"]
            .into_iter()
            .map(|_class| {
                admit_registration(&writes, async { panic!("overflow must never poll this") })
                    .expect_err("full pool rejects")
            })
            .collect();
        for error in &rejected {
            assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(error.code, "temporarily_unavailable");
            assert_eq!(error.retry, Some(1));
            assert_eq!(error.details, None);
        }
        for release in releases {
            let _ = release.send(());
        }
        writes.shutdown().await;
    }
}
