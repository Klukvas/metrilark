//! HTTP handlers for goal CRUD (3-05 S2).
use super::{Scoped, not_found, step_match};
use crate::{dto, error::ApiError};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_control::goal::GoalInput;
use metrilark_storage::projects::GoalView;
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
        "listGoals" => {
            let items = repository.list_goals(digest, rule, *org, *project).await?;
            Ok(Json(json!({"items": items.iter().map(view).collect::<Vec<_>>()})).into_response())
        }
        "createGoal" => {
            let input = parse_goal_input(body)?;
            let created = repository
                .create_goal(digest, rule, *org, *project, &input)
                .await?;
            Ok((StatusCode::CREATED, Json(view(&created))).into_response())
        }
        "updateGoal" => {
            let goal = segments
                .get(8)
                .and_then(|s| dto::parse_id("goal", s))
                .ok_or_else(not_found)?;
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct NamePatch {
                name: String,
            }
            let patch: NamePatch = dto::parse(body)?;
            let updated = repository
                .update_goal(digest, rule, *org, *project, goal, &patch.name)
                .await?;
            Ok(Json(view(&updated)).into_response())
        }
        "deleteGoal" => {
            let goal = segments
                .get(8)
                .and_then(|s| dto::parse_id("goal", s))
                .ok_or_else(not_found)?;
            repository
                .delete_goal(digest, rule, *org, *project, goal)
                .await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        _ => Err(ApiError::new(StatusCode::NOT_FOUND, "not_found")),
    }
}

fn view(goal: &GoalView) -> Value {
    json!({
        "id": dto::typeid("goal", goal.id),
        "name": goal.name,
        "match": goal.match_,
        "created_at": goal.created_at,
    })
}

fn parse_goal_input(body: &[u8]) -> Result<GoalInput, ApiError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Raw {
        name: String,
        #[serde(rename = "match")]
        match_: step_match::RawStep,
    }
    let raw: Raw = dto::parse(body)?;
    Ok(GoalInput {
        name: raw.name,
        match_: step_match::parse(raw.match_, "/match")?,
    })
}
