//! Organization deletion before the fence (ADR-0007, lifecycle.md «API»):
//! request, resource, cancel and «keep data».
use super::{Scoped, views};
use crate::error::ApiError;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_storage::tenancy::Requested;

pub async fn request(request: &Scoped<'_>) -> Result<Response, ApiError> {
    let (deletion, requested) = request
        .app
        .tenancy
        .request_deletion(
            &request.session.digest,
            request.rule,
            request.organization,
            request.app.plan.as_ref(),
        )
        .await?;
    let status = match requested {
        Requested::Created => StatusCode::ACCEPTED,
        Requested::Existing => StatusCode::OK,
    };
    Ok((status, Json(views::deletion(&deletion))).into_response())
}

pub async fn get(request: &Scoped<'_>) -> Result<Response, ApiError> {
    let deletion = request.app.tenancy.deletion(request.organization).await?;
    Ok(Json(views::deletion(&deletion)).into_response())
}

pub async fn cancel(request: &Scoped<'_>) -> Result<Response, ApiError> {
    let deletion = request
        .app
        .tenancy
        .cancel_deletion(
            &request.session.digest,
            request.rule,
            request.organization,
            request.app.plan.as_ref(),
            request.app.copy.clone(),
        )
        .await?;
    Ok(Json(views::deletion(&deletion)).into_response())
}

pub async fn keep_data(request: &Scoped<'_>) -> Result<Response, ApiError> {
    let kept = request
        .app
        .tenancy
        .keep_data(&request.session.digest, request.rule, request.organization)
        .await?;
    Ok(Json(crate::billing::views::subscription(&kept)).into_response())
}
