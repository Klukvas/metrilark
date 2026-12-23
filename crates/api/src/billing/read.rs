//! `listPlans`, `getSubscription` and `getCheckout` (4-04 S7).
use super::views;
use crate::{dto, error::ApiError, http::App};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;
use uuid::Uuid;

pub async fn plans(app: &App) -> Result<Response, ApiError> {
    let catalog = app.tenancy.plan_catalog().await?;
    let items: Vec<_> = catalog.iter().map(views::plan).collect();
    Ok(Json(json!({ "items": items })).into_response())
}

pub async fn subscription(app: &App, organization: Uuid) -> Result<Response, ApiError> {
    let kept = app.tenancy.subscription_view(organization).await?;
    Ok(Json(views::subscription(&kept)).into_response())
}

/// A malformed id cannot name a checkout: the same 404 as a foreign one.
pub async fn checkout(app: &App, organization: Uuid, path: &str) -> Result<Response, ApiError> {
    let id = path
        .rsplit('/')
        .next()
        .and_then(|raw| dto::parse_id("chk", raw))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))?;
    let stored = app.tenancy.checkout(organization, id).await?;
    Ok(Json(views::checkout(&stored)).into_response())
}
