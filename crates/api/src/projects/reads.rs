//! The project reads a report client needs first: which projects, goals and
//! funnels exist. A read token may call them too (ADR-0013).
use super::{funnels, goals, not_found, views};
use crate::{authz, bearer::Caller, dto, error::ApiError, http::App};
use axum::{
    Json,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

pub fn is_operation(name: &str) -> bool {
    matches!(name, "listProjects" | "listGoals" | "listFunnels")
}

pub async fn run(
    app: &App,
    name: &str,
    caller: Caller<'_>,
    path: &str,
) -> Result<Response, ApiError> {
    let rule = authz::rule(name)?;
    let scope = authz::Scope::parse(path);
    let org = authz::admit(&app.tenancy, rule, caller, scope).await?.0;
    let repository = app.auth.projects();
    let reader = caller.reader();
    if name == "listProjects" {
        let projects = repository.list_projects(reader, rule, org).await?;
        return Ok(items(projects.iter().map(views::project)));
    }
    let project = path
        .split('/')
        .nth(6)
        .and_then(|segment| dto::parse_id("prj", segment))
        .ok_or_else(not_found)?;
    match name {
        "listGoals" => {
            let list = repository.list_goals(reader, rule, org, project).await?;
            Ok(items(list.iter().map(goals::view)))
        }
        "listFunnels" => {
            let list = repository.list_funnels(reader, rule, org, project).await?;
            Ok(items(list.iter().map(funnels::view)))
        }
        _ => Err(not_found()),
    }
}

fn items(list: impl Iterator<Item = Value>) -> Response {
    Json(json!({"items": list.collect::<Vec<_>>()})).into_response()
}
