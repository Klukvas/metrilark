//! HTTP handlers for funnel CRUD (3-05 S2).
use super::{Scoped, not_found, step_match};
use crate::{dto, error::ApiError};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_control::goal::{FunnelInput, FunnelWindow};
use metrilark_storage::projects::{FunnelPatch, FunnelView};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) async fn run(
    request: &Scoped<'_>,
    name: &str,
    segments: &[&str],
    body: &[u8],
) -> Result<Response, ApiError> {
    let Scoped {
        repository,
        session,
        rule,
        org,
        project,
    } = request;
    let digest = &session.digest;
    match name {
        "listFunnels" => {
            let items = repository
                .list_funnels(digest, rule, *org, *project)
                .await?;
            Ok(Json(json!({"items": items.iter().map(view).collect::<Vec<_>>()})).into_response())
        }
        "createFunnel" => {
            let input = parse_funnel_input(body)?;
            let created = repository
                .create_funnel(digest, rule, *org, *project, &input)
                .await?;
            Ok((StatusCode::CREATED, Json(view(&created))).into_response())
        }
        "getFunnel" => {
            let funnel = segments
                .get(8)
                .and_then(|s| dto::parse_id("fnl", s))
                .ok_or_else(not_found)?;
            let item = repository
                .get_funnel(digest, rule, *org, *project, funnel)
                .await?;
            Ok(Json(view(&item)).into_response())
        }
        "updateFunnel" => {
            let funnel = segments
                .get(8)
                .and_then(|s| dto::parse_id("fnl", s))
                .ok_or_else(not_found)?;
            let patch = parse_funnel_patch(body)?;
            let updated = repository
                .update_funnel(digest, rule, *org, *project, funnel, patch)
                .await?;
            Ok(Json(view(&updated)).into_response())
        }
        "deleteFunnel" => {
            let funnel = segments
                .get(8)
                .and_then(|s| dto::parse_id("fnl", s))
                .ok_or_else(not_found)?;
            repository
                .delete_funnel(digest, rule, *org, *project, funnel)
                .await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        _ => Err(ApiError::new(StatusCode::NOT_FOUND, "not_found")),
    }
}

fn view(funnel: &FunnelView) -> Value {
    json!({
        "id": dto::typeid("fnl", funnel.id),
        "name": funnel.name,
        "steps": funnel.steps,
        "window": funnel.window,
        "created_at": funnel.created_at,
        "updated_at": funnel.updated_at,
    })
}

fn parse_funnel_input(body: &[u8]) -> Result<FunnelInput, ApiError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Raw {
        name: String,
        steps: Vec<step_match::RawStep>,
        window: Option<String>,
    }
    let raw: Raw = dto::parse(body)?;
    let steps = raw
        .steps
        .into_iter()
        .enumerate()
        .map(|(i, step)| step_match::parse(step, &format!("/steps/{i}")))
        .collect::<Result<Vec<_>, _>>()?;
    let window = match raw.window.as_deref() {
        None => FunnelWindow::Visit,
        Some(value) => FunnelWindow::parse(value)
            .ok_or_else(|| ApiError::field("/window", "invalid_format"))?,
    };
    Ok(FunnelInput {
        name: raw.name,
        steps,
        window,
    })
}

fn parse_funnel_patch(body: &[u8]) -> Result<FunnelPatch, ApiError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Raw {
        name: Option<String>,
        steps: Option<Vec<step_match::RawStep>>,
        window: Option<String>,
    }
    let raw: Raw = dto::parse(body)?;
    if raw.name.is_none() && raw.steps.is_none() && raw.window.is_none() {
        return Err(ApiError::field("/", "required"));
    }
    let steps = raw
        .steps
        .map(|steps| {
            steps
                .into_iter()
                .enumerate()
                .map(|(i, step)| step_match::parse(step, &format!("/steps/{i}")))
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let window = raw
        .window
        .as_deref()
        .map(|value| {
            FunnelWindow::parse(value).ok_or_else(|| ApiError::field("/window", "invalid_format"))
        })
        .transpose()?;
    Ok(FunnelPatch {
        name: raw.name,
        steps,
        window,
    })
}
