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
use metrilark_identity::{
    EmailForms, PasswordVerification, RateLimit, RawToken, SecretString, SessionDigest,
    StoredPassword,
};
use metrilark_storage::auth::{GoogleLink, NewSession, TokenKind};
use std::net::IpAddr;

pub(crate) mod failures;

/// Every login that reached verification and did not succeed (an
/// `invalid_credentials` outcome; the rate limiter may then answer 429/503
/// instead, the failure still counts).
/// Unlabelled on purpose: an unknown address and a wrong password must not
/// be told apart, and rejected or malformed requests are not counted.
#[cfg(test)]
const LOGIN_FAILURES_TOTAL: &str = "auth_login_failures_total";

fn record_login_failure() {
    // A literal keeps the alert-metrics scan complete.
    metrics::counter!("auth_login_failures_total").increment(1);
}

/// Only address-independent work belongs on the recovery response path.
pub async fn recovery(app: &App, ip: IpAddr, body: &[u8]) -> Result<Response, ApiError> {
    #[cfg(all(test, feature = "test-hooks"))]
    let parse = app.auth.timing.phase("recovery_parse");
    let input: dto::Email = dto::parse(body)?;
    let email = EmailForms::parse(&input.email)?;
    #[cfg(all(test, feature = "test-hooks"))]
    drop(parse);
    #[cfg(all(test, feature = "test-hooks"))]
    let rate = app.auth.timing.phase("recovery_rate");
    app.rates.check_mail(ip)?;
    #[cfg(all(test, feature = "test-hooks"))]
    drop(rate);
    #[cfg(all(test, feature = "test-hooks"))]
    let writable = app.auth.timing.phase("recovery_writable");
    app.auth.ensure_writable().await?;
    #[cfg(all(test, feature = "test-hooks"))]
    drop(writable);
    #[cfg(all(test, feature = "test-hooks"))]
    let mac_phase = app.auth.timing.phase("recovery_mac");
    let mac = app.keys.limit_mac(email.limit());
    #[cfg(all(test, feature = "test-hooks"))]
    drop(mac_phase);
    let auth = app.auth.clone();
    // A response collector must not include the background transaction's phases.
    #[cfg(feature = "test-hooks")]
    let auth = auth.with_timing(Default::default());
    #[cfg(all(test, feature = "test-hooks"))]
    let _admission = app.auth.timing.phase("recovery_admission");
    app.recovery_writes
        .try_submit(async move { auth.recovery(&email, mac).await })
        .map_err(|()| ApiError::unavailable())?;
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({"status": "accepted"})),
    )
        .into_response())
}

pub async fn login(
    app: &App,
    ip: IpAddr,
    body: &[u8],
    device: String,
    presented: Option<&SessionDigest>,
) -> Result<Response, ApiError> {
    let input: dto::Login = dto::parse(body)?;
    let email = EmailForms::parse(&input.email)?;
    if input.password.is_empty() {
        return Err(ApiError::field("/password", "too_short"));
    }
    let attempt = app.rates.check_login(ip, &email)?;
    app.auth.ensure_writable().await?;
    let candidate = app.auth.password_candidate(&email).await?;
    let password = SecretString::from(input.password);
    #[cfg(all(test, feature = "test-hooks"))]
    let argon = app.auth.timing.phase("argon2");
    let (verified, rehash) =
        verification(app, &password, candidate.as_ref().map(|c| &c.password)).await?;
    #[cfg(all(test, feature = "test-hooks"))]
    drop(argon);
    if !verified {
        // Both classes update the same in-memory budgets before releasing the
        // attempt guard. Persistence must never retain that reservation.
        record_login_failure();
        let result = app.rates.record_failure(&email);
        if let Some(candidate) = candidate {
            let auth = app.auth.clone();
            // The response harness must not collect work in the spawned task.
            #[cfg(feature = "test-hooks")]
            let auth = auth.with_timing(Default::default());
            let limit_mac = app.keys.limit_mac(email.limit());
            app.login_failures
                .submit(async move { auth.record_login_failure(&candidate, limit_mac).await })
                .await;
        }
        result?;
        return Err(failed_login(attempt.closure()));
    }
    let raw = RawToken::generate().map_err(|_| ApiError::unavailable())?;
    let new = NewSession {
        digest: raw.session_digest(),
        device_label: device,
    };
    let view = if let Some(candidate) = candidate {
        app.auth
            .finish_login(
                &candidate,
                verified,
                rehash.as_ref(),
                &new,
                presented,
                app.keys.limit_mac(email.limit()),
            )
            .await?
    } else {
        None
    };
    let Some(view) = view else {
        record_login_failure();
        app.rates.record_failure(&email)?;
        return Err(failed_login(attempt.closure()));
    };
    app.rates.record_success(ip, &email);
    let mut response = Json(dto::session(&view, &new.digest, &app.keys)).into_response();
    set_cookie(&mut response, &raw, &view);
    Ok(response)
}
/// A known pair admitted through the global closure gets the closure's own answer on a
/// wrong password, so the status does not reveal that the pair is known.
fn failed_login(closure: Option<RateLimit>) -> ApiError {
    match closure {
        Some(closure) => closure.into(),
        None => ApiError::new(StatusCode::UNAUTHORIZED, "invalid_credentials"),
    }
}
async fn verification(
    app: &App,
    password: &SecretString,
    stored: Option<&StoredPassword>,
) -> Result<(bool, Option<StoredPassword>), ApiError> {
    match app.passwords.verify(password, stored).await {
        PasswordVerification::Busy => Err(ApiError::unavailable()),
        PasswordVerification::Invalid => Ok((false, None)),
        PasswordVerification::Verified { rehash } => Ok((
            true,
            if rehash {
                match app.passwords.rehash(password).await {
                    Ok(password) => Some(password),
                    Err(_) => {
                        // A credential upgrade is optional after successful verification.
                        // Do not log the error, password, stored hash or account identity.
                        tracing::warn!(target: "metrilark_api::auth", code = "auth_password_rehash_failed");
                        None
                    }
                }
            } else {
                None
            },
        )),
    }
}
pub async fn reauth(
    app: &App,
    session: &Session,
    ip: IpAddr,
    body: &[u8],
) -> Result<Response, ApiError> {
    let input: dto::Password = dto::parse(body)?;
    if input.password.is_empty() {
        return Err(ApiError::field("/password", "too_short"));
    }
    let email = &session.view.user.email;
    let _attempt = app.rates.check_step_up(ip, email)?;
    let candidate = app.auth.password_candidate(email).await?;
    let password = SecretString::from(input.password);
    let (verified, rehash) =
        verification(app, &password, candidate.as_ref().map(|c| &c.password)).await?;
    let success = if let Some(candidate) = candidate {
        app.auth
            .reauthenticate(
                &session.digest,
                &candidate,
                verified,
                rehash.as_ref(),
                app.keys.limit_mac(email.limit()),
            )
            .await?
    } else {
        false
    };
    if !success {
        app.rates.record_failure(email)?;
        return Err(ApiError::new(StatusCode::FORBIDDEN, "invalid_credentials"));
    }
    app.rates.record_success(ip, email);
    let view = app
        .auth
        .session(&session.digest, false)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    let until = view
        .reauthenticated_until
        .ok_or_else(ApiError::unavailable)?;
    Ok(Json(
        serde_json::json!({"reauth_at":until-chrono::Duration::minutes(10),"valid_until":until}),
    )
    .into_response())
}
pub async fn confirm(
    app: &App,
    operation: &str,
    body: &[u8],
    device: String,
) -> Result<Response, ApiError> {
    let input: dto::TokenPassword = dto::parse(body)?;
    let token = RawToken::parse(&input.token).map_err(|_| ApiError::token())?;
    let kind = if operation == "confirmRegistration" {
        TokenKind::Registration
    } else {
        TokenKind::Recovery
    };
    let email = app
        .auth
        .preflight(&token.digest(), kind)
        .await?
        .ok_or_else(ApiError::token)?;
    let password = app
        .passwords
        .hash_new(&SecretString::from(input.password), &email)
        .await?;
    let raw = RawToken::generate().map_err(|_| ApiError::unavailable())?;
    let new = NewSession {
        digest: raw.session_digest(),
        device_label: device,
    };
    let view = if kind == TokenKind::Registration {
        app.auth
            .confirm_registration(&token.digest(), &password, None, &new)
            .await?
    } else {
        app.auth
            .confirm_recovery(
                &token.digest(),
                &password,
                &new,
                app.keys.limit_mac(email.limit()),
            )
            .await?
    };
    let mut response = Json(dto::session(&view, &new.digest, &app.keys)).into_response();
    set_cookie(&mut response, &raw, &view);
    Ok(response)
}
pub async fn change(
    app: &App,
    session: &Session,
    body: &[u8],
    device: String,
) -> Result<Response, ApiError> {
    // The view judged freshness on the database clock when the request
    // began; the change transaction checks it again under the session lock.
    if session.view.reauthenticated_until.is_none() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "reauth_required"));
    }
    let input: dto::NewPassword = dto::parse(body)?;
    let password = app
        .passwords
        .hash_new(
            &SecretString::from(input.new_password),
            &session.view.user.email,
        )
        .await
        .map_err(|error| {
            let mut error = ApiError::from(error);
            if let Some(details) = error.details.as_mut() {
                details["fields"][0]["path"] = serde_json::json!("/new_password");
            }
            error
        })?;
    let raw = RawToken::generate().map_err(|_| ApiError::unavailable())?;
    let new = NewSession {
        digest: raw.session_digest(),
        device_label: device,
    };
    let view = app
        .auth
        .change_password(
            &session.digest,
            &password,
            &new,
            app.keys.limit_mac(session.view.user.email.limit()),
            if input.keep_google {
                GoogleLink::Keep
            } else {
                GoogleLink::Remove
            },
        )
        .await?;
    let mut response = StatusCode::NO_CONTENT.into_response();
    set_cookie(&mut response, &raw, &view);
    Ok(response)
}

#[cfg(all(test, feature = "test-hooks"))]
pub(crate) mod tests;

#[cfg(all(test, feature = "test-hooks"))]
mod timing_tests;

#[cfg(all(test, feature = "test-hooks"))]
mod persistence_tests;

#[cfg(all(test, feature = "test-hooks"))]
mod recovery_timing_tests;

#[cfg(all(test, feature = "test-hooks"))]
mod recovery_tests;

#[cfg(all(test, feature = "test-hooks"))]
mod registration_timing_tests;

#[cfg(all(test, feature = "test-hooks"))]
mod registration_tests;

#[cfg(test)]
mod login_failure_metric_tests {
    use super::{LOGIN_FAILURES_TOTAL, record_login_failure};
    use metrilark_testkit::recorder::Recorded;

    #[test]
    fn the_counter_has_no_labels() {
        let recorded = Recorded::default();
        metrics::with_local_recorder(&recorded, record_login_failure);
        metrics::with_local_recorder(&recorded, record_login_failure);
        assert_eq!(recorded.counter(LOGIN_FAILURES_TOTAL), 2);
    }

    #[cfg(feature = "test-hooks")]
    #[tokio::test]
    #[ignore = "needs METRILARK_AUTH_TEST_PG_PORT set (any port: the lazy pool never connects on these paths)"]
    async fn malformed_and_empty_password_requests_are_not_counted() {
        let recorded = Recorded::default();
        let _local = metrics::set_default_local_recorder(&recorded);
        let app = super::tests::app(super::tests::engine(1, vec![]));
        let ip = "127.0.0.1".parse().expect("ip");
        for body in [
            &b"not json"[..],
            br#"{"email":"not-an-email","password":"x"}"#,
            br#"{"email":"a@example.com","password":""}"#,
        ] {
            let result = super::login(&app, ip, body, "device".into(), None).await;
            assert!(result.is_err());
        }
        assert_eq!(recorded.counter(LOGIN_FAILURES_TOTAL), 0);
    }
}
