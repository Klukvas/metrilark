//! `listExports` and `getExport`: the caller's own jobs only.
use super::views;
use crate::{
    dto,
    error::ApiError,
    http::{App, Session},
};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_control::authz::Rule;
use serde_json::json;
use uuid::Uuid;

/// An admitted call of an export route.
pub(super) struct Call<'a> {
    pub app: &'a App,
    pub session: &'a Session,
    pub rule: &'a Rule,
    pub organization: Uuid,
}

/// Newest first; the signed cursor names the last id of the page.
pub(super) async fn list(call: &Call<'_>, query: &str) -> Result<Response, ApiError> {
    let (cursor, limit) = dto::page(query)?;
    let user = call.session.view.user.id;
    let keys = &call.app.keys;
    let before = cursor
        .as_deref()
        .map(|raw| {
            dto::decode_scoped_cursor(dto::EXPORTS, raw, user, keys)
                .map(|(_, id)| id)
                .ok_or_else(|| ApiError::field("/cursor", "invalid"))
        })
        .transpose()?;
    let mut jobs = call
        .app
        .auth
        .exports()
        .list_exports(
            &call.session.digest,
            call.rule,
            call.organization,
            before,
            i64::from(limit) + 1,
        )
        .await?;
    let more = jobs.len() > limit as usize;
    jobs.truncate(limit as usize);
    let next = jobs
        .last()
        .filter(|_| more)
        .map(|last| dto::scoped_cursor(dto::EXPORTS, user, last.created_at, last.id, keys));
    let items: Vec<_> = jobs.iter().map(views::job).collect();
    Ok(Json(json!({"items": items, "next_cursor": next})).into_response())
}

/// A malformed id cannot name a job: the same 404 as someone else's.
pub(super) async fn get(call: &Call<'_>, path: &str) -> Result<Response, ApiError> {
    let id = path
        .rsplit('/')
        .next()
        .and_then(|raw| dto::parse_id("exp", raw))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))?;
    let job = call
        .app
        .auth
        .exports()
        .get_export(&call.session.digest, call.rule, call.organization, id)
        .await?;
    Ok(Json(views::job(&job)).into_response())
}
