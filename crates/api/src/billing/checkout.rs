//! `createCheckout` (4-04 S8). The seven situations of the contract are
//! decided in one storage transaction; this layer checks the request, picks
//! the provider and turns the outcome into the contract's answers.
use super::views;
use crate::{
    authz::{self, Scope},
    dto,
    error::ApiError,
    http::{App, Session},
};
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use metrilark_billing::limits::{BILLING_RESTORING_RETRY_SECS, PROVIDER_RETRY_SECS};
use metrilark_storage::billing::{CheckoutRequest, MutationError, ProviderHandle};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const OPERATION: &str = "createCheckout";
/// `CheckoutRequest.plan_id.maxLength`.
pub(super) const PLAN_ID_MAX_CHARS: usize = 64;
/// `ErrorDetails.fields[].path` of `plan_id` in a request body.
pub(super) const BODY_PLAN_FIELD: &str = "/plan_id";
/// `ErrorDetails.fields[].path` of the header (`header.<name>`).
const KEY_PATH: &str = "header.Idempotency-Key";

/// The `Idempotency-Key` header as it arrived; read before the body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyHeader {
    Missing,
    One(String),
    /// Sent more than once, or not text.
    Invalid,
}

impl KeyHeader {
    pub fn read(headers: &HeaderMap) -> Self {
        let mut values = headers.get_all("idempotency-key").iter();
        let Some(first) = values.next() else {
            return Self::Missing;
        };
        match (values.next(), first.to_str()) {
            (None, Ok(text)) => Self::One(text.to_owned()),
            _ => Self::Invalid,
        }
    }

    /// A UUID made by the client for one intent (OpenAPI `IdempotencyKey`).
    pub(super) fn parse(&self) -> Result<Uuid, ApiError> {
        match self {
            Self::Missing => Err(ApiError::field(KEY_PATH, "required")),
            Self::One(text) => {
                Uuid::try_parse(text).map_err(|_| ApiError::field(KEY_PATH, "invalid_format"))
            }
            Self::Invalid => Err(ApiError::field(KEY_PATH, "invalid_format")),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Body {
    pub(super) plan_id: String,
}

pub async fn create(
    app: &App,
    session: &Session,
    path: &str,
    body: &[u8],
    key: &KeyHeader,
) -> Result<Response, ApiError> {
    let rule = authz::rule(OPERATION)?;
    // A foreign organization learns nothing of the request: 403 first.
    let (organization, _) = authz::admit(&app.tenancy, rule, session, Scope::parse(path)).await?;
    let idempotency_key = key.parse()?;
    let input: Body = dto::parse(body)?;
    if input.plan_id.chars().count() > PLAN_ID_MAX_CHARS {
        return Err(ApiError::field(BODY_PLAN_FIELD, "too_long"));
    }
    let request = CheckoutRequest {
        plan_id: &input.plan_id,
        idempotency_key,
        request_hash: request_hash(&input.plan_id),
        new_id: Uuid::new_v4(),
    };
    let checkout = app
        .tenancy
        .create_checkout(&session.digest, rule, organization, &request, provider(app))
        .await
        .map_err(refused)?;
    Ok((StatusCode::CREATED, Json(views::checkout(&checkout))).into_response())
}

/// SHA-256 of the body as the API read it (D-8): the same `plan_id` is the
/// same request, whatever whitespace or key order the client sent.
pub(super) fn request_hash(plan_id: &str) -> [u8; 32] {
    let canonical = json!({ "plan_id": plan_id }).to_string();
    Sha256::digest(canonical.as_bytes()).into()
}

/// The contract answer of a refused billing mutation; `plan_field` is where
/// the request named the plan (`/plan_id` in a body, `query.plan_id`).
pub(super) fn refused_at(error: MutationError, plan_field: &'static str) -> ApiError {
    match error {
        MutationError::Tenancy(error) => error.into(),
        MutationError::BillingRestoring => ApiError {
            retry: Some(BILLING_RESTORING_RETRY_SECS),
            ..ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "billing_restoring")
        },
        MutationError::NotAllowed => ApiError::field(plan_field, "not_allowed"),
        MutationError::KeyReused => ApiError::field(KEY_PATH, "reused"),
        MutationError::InvalidState => ApiError::new(StatusCode::CONFLICT, "invalid_state"),
        MutationError::RateLimited { retry_after } => ApiError {
            retry: Some(retry_after),
            scope: Some("organization"),
            ..ApiError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited")
        },
        MutationError::ProviderUnavailable { reason } => {
            // A release build has no provider by design (D-11): no alert.
            if reason != "not_configured" {
                tracing::warn!(target: "metrilark_api::billing", code = "billing_provider_unavailable", reason, "billing provider call failed");
            }
            ApiError {
                retry: Some(PROVIDER_RETRY_SECS),
                ..ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable")
            }
        }
    }
}

fn refused(error: MutationError) -> ApiError {
    refused_at(error, BODY_PLAN_FIELD)
}

/// The provider a mutation may call; none in a build without one (D-11).
pub(super) fn provider(app: &App) -> Option<ProviderHandle<'_>> {
    app.billing.primary().map(|(name, adapter)| ProviderHandle {
        name,
        adapter: adapter.as_ref(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn key_header_is_one_uuid() {
        let mut headers = HeaderMap::new();
        assert_eq!(KeyHeader::read(&headers), KeyHeader::Missing);
        let key = "0b6f9a52-3c1d-4e8f-9a7b-1c2d3e4f5a01";
        headers.insert("idempotency-key", HeaderValue::from_static(key));
        let one = KeyHeader::read(&headers);
        assert_eq!(one.parse().ok(), Uuid::try_parse(key).ok());
        headers.append("idempotency-key", HeaderValue::from_static(key));
        assert_eq!(KeyHeader::read(&headers), KeyHeader::Invalid);
        for header in [
            KeyHeader::Missing,
            KeyHeader::Invalid,
            KeyHeader::One("not-a-uuid".into()),
        ] {
            let error = header.parse().expect_err("refused");
            assert_eq!(error.status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(error.code, "validation_failed");
        }
    }

    #[test]
    fn the_same_plan_is_the_same_request() {
        assert_eq!(request_hash("paid_1m"), request_hash("paid_1m"));
        assert_ne!(request_hash("paid_1m"), request_hash("paid_5m"));
    }

    #[test]
    fn refusals_keep_their_contract_answers() {
        let cases = [
            (
                MutationError::BillingRestoring,
                503,
                "billing_restoring",
                Some(120),
            ),
            (MutationError::NotAllowed, 422, "validation_failed", None),
            (MutationError::KeyReused, 422, "validation_failed", None),
            (MutationError::InvalidState, 409, "invalid_state", None),
            (
                MutationError::RateLimited { retry_after: 1_260 },
                429,
                "rate_limited",
                Some(1_260),
            ),
            (
                MutationError::ProviderUnavailable { reason: "timeout" },
                503,
                "temporarily_unavailable",
                Some(30),
            ),
            (
                MutationError::ProviderUnavailable {
                    reason: "not_configured",
                },
                503,
                "temporarily_unavailable",
                Some(30),
            ),
        ];
        for (error, status, code, retry) in cases {
            let answer = refused(error);
            assert_eq!(
                (answer.status.as_u16(), answer.code, answer.retry),
                (status, code, retry)
            );
        }
        let limited = refused(MutationError::RateLimited { retry_after: 60 });
        assert_eq!(limited.scope, Some("organization"));
        let not_allowed = refused(MutationError::NotAllowed);
        assert_eq!(
            not_allowed.details,
            Some(json!({"fields":[{"path":"/plan_id","code":"not_allowed"}]}))
        );
    }
}
