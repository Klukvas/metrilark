//! `receiveBillingWebhook` (4-04 S6). The provider authenticates by the
//! signature over the raw body, never by a session: the policy layer lets
//! this operation through untouched (no Origin, CSRF or cookie read), and
//! Caddy strips `Cookie` and `Authorization` before it. The body is never
//! logged or stored; the inbox keeps its SHA-256.
use super::providers::Providers;
use crate::{error::ApiError, http::App, operations};
use axum::{
    extract::Request,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use metrilark_billing::adapter::{ProviderAdapter, WebhookRejected};
use metrilark_billing::limits::WEBHOOK_BODY_MAX_BYTES;
use metrilark_storage::billing::Received;
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub const OPERATION: &str = "receiveBillingWebhook";

pub async fn receive(app: &App, request: Request) -> Result<Response, ApiError> {
    let headers = request.headers().clone();
    let request_path = request.uri().path().to_owned();
    let declared = operations::declared_length(&headers);
    // The budget is checked before anything is looked up or read.
    if declared.is_some_and(|length| length > WEBHOOK_BODY_MAX_BYTES as u64) {
        return Err(ApiError::payload_too_large());
    }
    if !crate::http::json_type(&headers) {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
        ));
    }
    let request_id = request
        .extensions()
        .get::<crate::http::RequestId>()
        .map(|id| id.0.clone());
    let body = operations::read_body(
        request.into_body(),
        WEBHOOK_BODY_MAX_BYTES,
        declared,
        request_id.as_deref(),
    )
    .await?;
    // Transport first, as for every operation: 413 and 415 come before 404.
    let name = request_path.rsplit('/').next().unwrap_or_default();
    let adapter = provider(&app.billing, name)?;
    let signature = single(&headers, adapter.signature_header());
    let event = adapter
        .verify_webhook(signature.as_deref(), &body, Utc::now())
        .map_err(rejected)?;
    let payload_hash: [u8; 32] = Sha256::digest(&body).into();
    match app
        .tenancy
        .receive_webhook(name, &event, &payload_hash)
        .await?
    {
        Received::Replay | Received::Done => {}
        Received::Stale {
            organization,
            subscription_ref,
        } => {
            // An older event than the stored row: the provider's present
            // state decides. Unavailable → 503, and the provider retries.
            let snapshot = adapter
                .fetch_subscription(&subscription_ref)
                .await
                .map_err(|_| ApiError::unavailable())?;
            app.tenancy
                .apply_provider_state(name, &event.id, organization, &snapshot)
                .await?;
        }
    }
    Ok(StatusCode::OK.into_response())
}

/// An unlisted provider is not a route (OpenAPI: 404).
fn provider(providers: &Providers, name: &str) -> Result<Arc<dyn ProviderAdapter>, ApiError> {
    providers
        .get(name)
        .cloned()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))
}

/// A header sent more than once is no signature.
fn single(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    value.to_str().ok().map(str::to_owned)
}

/// Bad signature and stale timestamp are one indistinguishable 401.
fn rejected(reason: WebhookRejected) -> ApiError {
    match reason {
        WebhookRejected::Unauthorized => ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized"),
        WebhookRejected::Malformed(_) => ApiError::new(StatusCode::BAD_REQUEST, "invalid_payload"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn webhook_budget_is_the_transport_budget() {
        assert_eq!(
            crate::operations::body_limit(super::OPERATION),
            super::WEBHOOK_BODY_MAX_BYTES
        );
    }
}
