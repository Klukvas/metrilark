//! `changePlan` (4-04 S9). The situations of the contract are decided in one
//! storage transaction; this layer checks the request and turns the outcome
//! into the contract's answers, the same way as `createCheckout`.
use super::checkout::{self, BODY_PLAN_FIELD, Body, KeyHeader, PLAN_ID_MAX_CHARS};
use super::views;
use crate::{
    authz::{self, Scope},
    dto,
    error::ApiError,
    http::{App, Session},
};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_storage::billing::ChangeRequest;

pub const OPERATION: &str = "changePlan";

/// 202 answers with the subscription as it reads after the change; the
/// change itself shows there once the provider confirms it (D-14).
pub async fn change(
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
    let request = ChangeRequest {
        plan_id: &input.plan_id,
        idempotency_key,
        request_hash: checkout::request_hash(&input.plan_id),
    };
    app.tenancy
        .change_plan(
            &session.digest,
            rule,
            organization,
            &request,
            checkout::provider(app),
        )
        .await
        .map_err(|error| checkout::refused_at(error, BODY_PLAN_FIELD))?;
    let kept = app.tenancy.subscription_view(organization).await?;
    Ok((StatusCode::ACCEPTED, Json(views::subscription(&kept))).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn field(error: ApiError) -> (u16, serde_json::Value) {
        (error.status.as_u16(), error.details.expect("fields"))
    }

    #[test]
    fn a_plan_outside_the_catalog_is_named_in_the_body() {
        use metrilark_storage::billing::MutationError;
        let body = checkout::refused_at(MutationError::NotAllowed, BODY_PLAN_FIELD);
        assert_eq!(
            field(body),
            (
                422,
                json!({"fields":[{"path":"/plan_id","code":"not_allowed"}]})
            )
        );
    }
}
