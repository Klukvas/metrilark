//! Sign-in with Google (ADR-0014). The browser brings Google's answer to
//! `complete`; everything it may change is decided again there, under the row
//! locks of `metrilark_storage::auth`.
use crate::{
    dto,
    error::ApiError,
    http::{App, FLOW_COOKIE, Session, set_cookie},
    operations::submit_registration,
};
use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use metrilark_identity::google::{
    FLOW_LIFETIME_SECONDS, FlowRequest, GoogleIdentity, Intent, ReturnedFlow, verify_id_token,
};
use metrilark_identity::{ExposeSecret, RawToken, SecretString, SessionDigest};
use metrilark_storage::auth::{
    GoogleError, GoogleLogin, NewSession, PasswordState, SessionView, SignInMethods,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::IpAddr;

mod client;
mod return_path;

pub use client::GoogleClient;
use client::{ExchangeError, Slot};
use return_path::return_path;

/// Two first sign-ins may race for one address; the loser looks again.
const SIGN_IN_ATTEMPTS: usize = 3;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    intent: StartIntent,
    return_to: Option<String>,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StartIntent {
    SignIn,
    Link,
    StepUp,
}
impl From<StartIntent> for Intent {
    fn from(intent: StartIntent) -> Self {
        match intent {
            StartIntent::SignIn => Self::SignIn,
            StartIntent::Link => Self::Link,
            StartIntent::StepUp => Self::StepUp,
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Complete {
    code: SecretString,
    state: SecretString,
}

/// What the request itself says about its sender.
#[derive(Debug)]
pub struct Sender<'a> {
    pub ip: IpAddr,
    pub session: Option<&'a Session>,
    pub device: String,
    pub flow_cookie: Option<SecretString>,
    pub request_id: Option<String>,
}

pub fn methods(app: &App) -> Response {
    Json(json!({"google": app.google.is_some()})).into_response()
}

pub async fn start(app: &App, sender: &Sender<'_>, body: &[u8]) -> Result<Response, ApiError> {
    let google = enabled(app)?;
    let input: Start = dto::parse(body)?;
    app.rates.check_google_start(sender.ip)?;
    let intent = Intent::from(input.intent);
    let session = match intent {
        Intent::SignIn => None,
        Intent::Link => Some(fresh_session(sender.session)?),
        Intent::StepUp => {
            let session = sender.session.ok_or_else(unauthorized)?;
            let methods = app.auth.sign_in_methods(session.view.user.id).await?;
            if step_up(&methods, true) != StepUp::Google {
                return Err(password_required());
            }
            Some(session)
        }
    };
    let request = FlowRequest {
        intent,
        session: session.map(|session| &session.digest),
        return_to: return_path(input.return_to.as_deref()),
    };
    let flow = app
        .keys
        .start_google_flow(&request, chrono::Utc::now())
        .map_err(|_| ApiError::unavailable())?;
    let url = google.authorization_url(&flow, intent);
    let mut response = Json(json!({"authorization_url": url})).into_response();
    append_flow_cookie(
        &mut response,
        flow.cookie.expose_secret(),
        FLOW_LIFETIME_SECONDS,
    );
    Ok(response)
}

/// Until the code goes to Google every refusal leaves the flow as it was, so
/// the page may try again. From then on the flow is over, whatever comes out.
pub async fn complete(app: &App, sender: &Sender<'_>, body: &[u8]) -> Result<Response, ApiError> {
    let google = enabled(app)?;
    let input: Complete = dto::parse(body)?;
    app.rates.check_google_complete(sender.ip)?;
    let flow = sender
        .flow_cookie
        .as_ref()
        .and_then(|cookie| {
            app.keys.return_google_flow(
                cookie.expose_secret(),
                input.state.expose_secret(),
                chrono::Utc::now(),
            )
        })
        .ok_or_else(failed)?;
    let session = bound_session(&flow, sender.session)?;
    app.auth.ensure_writable().await?;
    app.rates.check_google_grants()?;
    let slot = google.slot().ok_or_else(ApiError::unavailable)?;
    let outcome = match redeem(app, google, input.code, &flow, slot).await {
        Ok(identity) => apply(app, sender, session, &flow, &identity).await,
        Err(error) => Err(error),
    };
    let mut response = outcome.unwrap_or_else(|error| {
        match &sender.request_id {
            Some(id) => error.with_request_id(id.clone()),
            None => error,
        }
        .into_response()
    });
    append_flow_cookie(&mut response, "", 0);
    Ok(response)
}

/// The link and the step-up belong to the session that started them.
fn bound_session<'a>(
    flow: &ReturnedFlow,
    session: Option<&'a Session>,
) -> Result<Option<&'a Session>, ApiError> {
    if flow.intent == Intent::SignIn {
        return Ok(session);
    }
    let session = session
        .filter(|session| flow.is_bound_to(&session.digest))
        .ok_or_else(failed)?;
    if flow.intent == Intent::Link {
        fresh_session(Some(session))?;
    }
    Ok(Some(session))
}

async fn redeem(
    app: &App,
    google: &GoogleClient,
    code: SecretString,
    flow: &ReturnedFlow,
    slot: Slot,
) -> Result<GoogleIdentity, ApiError> {
    let token = google
        .exchange(code, flow, slot)
        .await
        .map_err(|error| match error {
            ExchangeError::Refused => {
                if app.rates.record_google_refused_grant() {
                    report_closed();
                }
                failed()
            }
            ExchangeError::Unavailable => ApiError::unavailable(),
        })?;
    verify_id_token(
        token.expose_secret(),
        google.client_id(),
        &flow.nonce,
        chrono::Utc::now(),
    )
    .map_err(|_| failed())
}

/// An operator is told: until the window passes nobody signs in with Google.
fn report_closed() {
    metrics::counter!("auth_google_sign_in_closed_total").increment(1);
    tracing::warn!(target: "metrilark_api::auth", code = "google_refused_codes", "google sign-in closed by refused codes");
}

async fn apply(
    app: &App,
    sender: &Sender<'_>,
    session: Option<&Session>,
    flow: &ReturnedFlow,
    identity: &GoogleIdentity,
) -> Result<Response, ApiError> {
    let subject = &identity.subject;
    let outcome = match (flow.intent, session) {
        (Intent::SignIn, _) => return sign_in(app, sender, session, flow, identity).await,
        (Intent::Link, Some(session)) => {
            let mac = app.keys.limit_mac(session.view.user.email.limit());
            app.auth.google_link(&session.digest, subject, mac).await?;
            "linked"
        }
        (Intent::StepUp, Some(session)) => {
            app.auth
                .google_reauthenticate(&session.digest, subject)
                .await?;
            "reauthenticated"
        }
        (Intent::Link | Intent::StepUp, None) => return Err(failed()),
    };
    Ok(Json(json!({"outcome": outcome, "return_to": flow.return_to})).into_response())
}

async fn sign_in(
    app: &App,
    sender: &Sender<'_>,
    session: Option<&Session>,
    flow: &ReturnedFlow,
    identity: &GoogleIdentity,
) -> Result<Response, ApiError> {
    let raw = RawToken::generate().map_err(|_| ApiError::unavailable())?;
    let new = NewSession {
        digest: raw.session_digest(),
        device_label: sender.device.clone(),
    };
    let login = GoogleLogin {
        new: &new,
        presented: session.map(|session| &session.digest),
    };
    let Some(view) = signed_in_session(app, identity, &login).await? else {
        // Google does not vouch for this mailbox, so it is proven the usual
        // way. An existing account gets the same answer and its own letter.
        let email = identity.verified_email.clone().ok_or_else(failed)?;
        submit_registration(app, sender.ip, email).await?;
        return Ok(Json(json!({
            "outcome": "confirmation_sent",
            "return_to": flow.return_to,
        }))
        .into_response());
    };
    let mut response = Json(signed_in(app, &view, &new.digest, flow)).into_response();
    set_cookie(&mut response, &raw, &view);
    Ok(response)
}

fn signed_in(app: &App, view: &SessionView, digest: &SessionDigest, flow: &ReturnedFlow) -> Value {
    json!({
        "outcome": "signed_in",
        "return_to": flow.return_to,
        "session": dto::session(view, digest, &app.keys),
    })
}

/// `None` when the identity opens nothing and its address proves nothing.
async fn signed_in_session(
    app: &App,
    identity: &GoogleIdentity,
    login: &GoogleLogin<'_>,
) -> Result<Option<SessionView>, ApiError> {
    let proven = identity
        .verified_email
        .as_ref()
        .filter(|email| GoogleIdentity::is_authoritative(email));
    let mailbox = proven.map(|email| (email, app.keys.limit_mac(email.limit())));
    let mut placeholder = None;
    for _ in 0..SIGN_IN_ATTEMPTS {
        let found = app
            .auth
            .google_sign_in(&identity.subject, mailbox, login)
            .await?;
        let (None, Some(email)) = (&found, proven) else {
            return Ok(found);
        };
        let hash = match placeholder.take() {
            Some(hash) => hash,
            None => unusable_password(app).await?,
        };
        let created = app
            .auth
            .google_register(
                &identity.subject,
                email,
                identity.name.as_deref(),
                &hash,
                login,
            )
            .await?;
        if created.is_some() {
            return Ok(created);
        }
        placeholder = Some(hash);
    }
    Err(ApiError::unavailable())
}

/// Every account has a password row (ADR-0003); this one opens nothing.
async fn unusable_password(app: &App) -> Result<metrilark_identity::StoredPassword, ApiError> {
    let random = RawToken::generate().map_err(|_| ApiError::unavailable())?;
    Ok(app.passwords.rehash(&random.expose()).await?)
}

pub async fn my_methods(app: &App, session: &Session) -> Result<Response, ApiError> {
    let methods = app.auth.sign_in_methods(session.view.user.id).await?;
    let available = app.google.is_some();
    Ok(Json(json!({
        "password": methods.password == PasswordState::Working,
        "google": methods.google_connected_at.map(|at| json!({"connected_at": at})),
        "google_available": available,
        "step_up": step_up(&methods, available).as_str(),
    }))
    .into_response())
}

/// Works with the sign-in switched off too: a link can always be removed.
pub async fn disconnect(app: &App, session: &Session) -> Result<Response, ApiError> {
    let session = fresh_session(Some(session))?;
    let mac = app.keys.limit_mac(session.view.user.email.limit());
    app.auth.google_disconnect(&session.digest, mac).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// How the account confirms a sensitive action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepUp {
    Password,
    Google,
    /// Neither works; recovery sets a password first.
    Recovery,
}
impl StepUp {
    fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Google => "google",
            Self::Recovery => "recovery",
        }
    }
}
fn step_up(methods: &SignInMethods, google_available: bool) -> StepUp {
    match methods.password {
        PasswordState::Working => StepUp::Password,
        PasswordState::NeverSet if google_available && methods.google_connected_at.is_some() => {
            StepUp::Google
        }
        PasswordState::NeverSet | PasswordState::Disabled => StepUp::Recovery,
    }
}

fn enabled(app: &App) -> Result<&GoogleClient, ApiError> {
    app.google
        .as_ref()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))
}
fn fresh_session(session: Option<&Session>) -> Result<&Session, ApiError> {
    let session = session.ok_or_else(unauthorized)?;
    if session.view.reauthenticated_until.is_none() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "reauth_required"));
    }
    Ok(session)
}
fn unauthorized() -> ApiError {
    ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized")
}
/// One answer for every reason: which check failed helps only an attacker.
fn failed() -> ApiError {
    ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "google_sign_in_failed")
}
fn password_required() -> ApiError {
    ApiError::new(StatusCode::CONFLICT, "password_required")
}
impl From<GoogleError> for ApiError {
    fn from(error: GoogleError) -> Self {
        match error {
            GoogleError::Refused => failed(),
            GoogleError::Conflict => Self::new(StatusCode::CONFLICT, "google_account_conflict"),
            GoogleError::PasswordRequired => password_required(),
            GoogleError::Auth(error) => error.into(),
        }
    }
}

/// Appended: a sign-in sets the session cookie in the same answer.
fn append_flow_cookie(response: &mut Response, value: &str, max_age: i64) {
    let cookie =
        format!("{FLOW_COOKIE}={value}; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}");
    if let Ok(cookie) = HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
}

#[cfg(all(test, feature = "test-hooks"))]
mod http_tests;
