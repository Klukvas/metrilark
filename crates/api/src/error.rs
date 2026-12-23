use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use metrilark_identity::{EmailError, PasswordError, RateLimit};
use metrilark_storage::auth::AuthError;
use serde_json::{Value, json};

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub details: Option<Value>,
    pub retry: Option<u64>,
    pub scope: Option<&'static str>,
    pub request_id: Option<String>,
}
/// `Retry-After` for 503 (contract 0-40 allows 1..=300). Short: most outages here
/// are a pool timeout or a failover, and clients add their own backoff on top.
const UNAVAILABLE_RETRY_SECS: u64 = 1;

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str) -> Self {
        Self {
            status,
            code,
            details: None,
            retry: None,
            scope: None,
            request_id: None,
        }
    }
    pub fn with_request_id(mut self, id: String) -> Self {
        self.request_id = Some(id);
        self
    }
    pub fn field(path: &'static str, code: &'static str) -> Self {
        Self {
            details: Some(json!({"fields":[{"path":path,"code":code}]})),
            ..Self::new(StatusCode::UNPROCESSABLE_ENTITY, "validation_failed")
        }
    }
    pub fn field_owned(path: impl Into<String>, code: &'static str) -> Self {
        Self {
            details: Some(json!({"fields":[{"path":path.into(),"code":code}]})),
            ..Self::new(StatusCode::UNPROCESSABLE_ENTITY, "validation_failed")
        }
    }
    pub fn unavailable() -> Self {
        Self {
            retry: Some(UNAVAILABLE_RETRY_SECS),
            ..Self::new(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable")
        }
    }
    pub fn payload_too_large() -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large")
    }
    pub fn token() -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, "token_invalid")
    }
}
/// `message` is screen copy, not contract, except where the contract names
/// the text (consilium 3-10 Q7): `invalid_credentials` and `not_member`.
fn message(code: &str) -> &'static str {
    match code {
        "invalid_credentials" => "Неверный email или пароль",
        "not_member" => "Нет доступа к этой организации.",
        _ => "Request could not be completed",
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({"code":self.code,"message":message(self.code)});
        if let Some(id) = self.request_id {
            body["request_id"] = json!(id);
        }
        if let Some(details) = self.details {
            body["details"] = details;
        }
        if let Some(scope) = self.scope {
            body["scope"] = json!(scope);
        }
        let mut response = (self.status, Json(body)).into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Some(retry) = self.retry
            && let Ok(value) = HeaderValue::from_str(&retry.max(1).to_string())
        {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        response
    }
}
impl From<AuthError> for ApiError {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::Unauthorized => Self::new(StatusCode::UNAUTHORIZED, "unauthorized"),
            AuthError::TokenInvalid => Self::token(),
            AuthError::AlreadyExists => Self::new(StatusCode::CONFLICT, "already_exists"),
            AuthError::ReauthenticationRequired => {
                Self::new(StatusCode::FORBIDDEN, "reauth_required")
            }
            AuthError::UserRateLimited { retry_after } => Self {
                retry: Some(retry_after),
                scope: Some("user"),
                ..Self::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited")
            },
            AuthError::InvalidInput => Self::field("/", "invalid"),
            AuthError::NotFound => Self::new(StatusCode::NOT_FOUND, "not_found"),
            AuthError::Unavailable | AuthError::StoredDataInvalid => Self::unavailable(),
        }
    }
}
impl From<EmailError> for ApiError {
    fn from(error: EmailError) -> Self {
        Self::field(
            "/email",
            match error {
                EmailError::Invalid => "email_invalid",
                EmailError::Unsupported => "email_unsupported",
            },
        )
    }
}
impl From<PasswordError> for ApiError {
    fn from(error: PasswordError) -> Self {
        match error {
            PasswordError::Busy
            | PasswordError::HashFailure
            | PasswordError::InvalidConfiguration => Self::unavailable(),
            PasswordError::TooShort => Self::field("/password", "password_too_short"),
            PasswordError::TooLong => Self::field("/password", "too_long"),
            PasswordError::Context => Self::field("/password", "password_context"),
            PasswordError::Breached => Self::field("/password", "password_breached"),
        }
    }
}
impl From<RateLimit> for ApiError {
    fn from(error: RateLimit) -> Self {
        Self {
            retry: Some(error.retry_after.as_secs().max(1)),
            scope: if error.global {
                None
            } else {
                Some("ip_prefix")
            },
            ..Self::new(
                if error.global {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::TOO_MANY_REQUESTS
                },
                if error.global {
                    "temporarily_unavailable"
                } else {
                    "rate_limited"
                },
            )
        }
    }
}
