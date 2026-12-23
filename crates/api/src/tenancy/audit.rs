use super::{Scoped, views};
use crate::{dto, error::ApiError};
use axum::{
    Json,
    response::{IntoResponse, Response},
};
use metrilark_storage::tenancy::AuditCursor;
use serde_json::json;

/// Newest first. The cursor is signed for this organization's audit only.
pub async fn list(request: &Scoped<'_>, query: &str) -> Result<Response, ApiError> {
    let keys = &request.app.keys;
    let (cursor, limit) = dto::page(query)?;
    let cursor = cursor
        .as_deref()
        .map(|raw| {
            dto::decode_scoped_cursor(dto::AUDIT_EVENTS, raw, request.organization, keys)
                .map(|(at, id)| AuditCursor { at, id })
                .ok_or_else(|| ApiError::field("/cursor", "invalid"))
        })
        .transpose()?;
    let page = request
        .app
        .tenancy
        .audit_page(request.organization, cursor, limit)
        .await?;
    let next = page
        .next
        .map(|c| dto::scoped_cursor(dto::AUDIT_EVENTS, request.organization, c.at, c.id, keys));
    let items: Vec<_> = page.items.iter().map(views::audit).collect();
    Ok(Json(json!({"items": items, "next_cursor": next})).into_response())
}
