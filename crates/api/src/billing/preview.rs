//! `previewPlanChange` (4-04 S9): the refusals of `changePlan` for the same
//! `plan_id`, without step-up and without the read-only 503; the provider is
//! asked for its period, so a preview needs it up (OpenAPI 503).
use super::checkout::{self, PLAN_ID_MAX_CHARS};
use super::views;
use crate::{
    authz::{self, Scope},
    error::ApiError,
    http::{App, Session},
};
use axum::{
    Json,
    response::{IntoResponse, Response},
};

pub const OPERATION: &str = "previewPlanChange";
/// `ErrorDetails.fields[].path` of the `plan_id` parameter.
const QUERY_PLAN_FIELD: &str = "query.plan_id";

pub async fn preview(
    app: &App,
    session: &Session,
    path: &str,
    query: &str,
) -> Result<Response, ApiError> {
    let rule = authz::rule(OPERATION)?;
    let (organization, _) = authz::admit(&app.tenancy, rule, session, Scope::parse(path)).await?;
    let plan_id = plan_id(query)?;
    let preview = app
        .tenancy
        .preview_plan_change(
            &session.digest,
            rule,
            organization,
            &plan_id,
            checkout::provider(app),
        )
        .await
        .map_err(|error| checkout::refused_at(error, QUERY_PLAN_FIELD))?;
    Ok(Json(views::plan_change_preview(&plan_id, &preview)).into_response())
}

/// The one `plan_id` parameter (OpenAPI: required, at most 64 characters).
/// The operation has no 400: a malformed query is 422 like a wrong value.
/// Parameters the operation does not declare are ignored, as elsewhere.
fn plan_id(query: &str) -> Result<String, ApiError> {
    let mut plan_id = None;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if key != "plan_id" {
            continue;
        }
        if plan_id.is_some() {
            return Err(ApiError::field(QUERY_PLAN_FIELD, "invalid_format"));
        }
        plan_id = Some(value.into_owned());
    }
    let plan_id = plan_id.ok_or_else(|| ApiError::field(QUERY_PLAN_FIELD, "required"))?;
    if plan_id.chars().count() > PLAN_ID_MAX_CHARS {
        return Err(ApiError::field(QUERY_PLAN_FIELD, "too_long"));
    }
    Ok(plan_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_storage::billing::MutationError;
    use serde_json::json;

    fn field(error: ApiError) -> (u16, serde_json::Value) {
        (error.status.as_u16(), error.details.expect("fields"))
    }

    #[test]
    fn preview_takes_one_plan_id() {
        assert_eq!(plan_id("plan_id=paid_5m").ok().as_deref(), Some("paid_5m"));
        assert_eq!(plan_id("plan_id=cancel").ok().as_deref(), Some("cancel"));
        let refused = |query: &str, path: &str, code: &str| {
            let (status, details) = field(plan_id(query).expect_err(query));
            assert_eq!(status, 422, "{query}");
            assert_eq!(
                details,
                json!({"fields":[{"path":path,"code":code}]}),
                "{query}"
            );
        };
        refused("", QUERY_PLAN_FIELD, "required");
        refused("plan=paid_5m", QUERY_PLAN_FIELD, "required");
        assert_eq!(
            plan_id("x=1&plan_id=resume").ok().as_deref(),
            Some("resume")
        );
        refused("plan_id=a&plan_id=b", QUERY_PLAN_FIELD, "invalid_format");
        refused(
            &format!("plan_id={}", "a".repeat(65)),
            QUERY_PLAN_FIELD,
            "too_long",
        );
        assert!(plan_id(&format!("plan_id={}", "a".repeat(64))).is_ok());
    }

    #[test]
    fn a_plan_outside_the_catalog_is_named_in_the_query() {
        let refused = checkout::refused_at(MutationError::NotAllowed, QUERY_PLAN_FIELD);
        assert_eq!(
            field(refused),
            (
                422,
                json!({"fields":[{"path":"query.plan_id","code":"not_allowed"}]})
            )
        );
    }
}
