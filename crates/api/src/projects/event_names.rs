//! `listEventNames`: registry names for the goal/funnel editor (3-05 S5).
//!
//! Suggestions only: `createGoal` / `createFunnel` validate the name format and
//! never look the name up in the registry, so a name typed by hand that the
//! registry has not seen yet is accepted (ADR-0006 п. 8).
use super::Scoped;
use crate::error::ApiError;
use axum::{
    Json,
    response::{IntoResponse, Response},
};
use metrilark_control::event_name::event_name_ok;
use metrilark_storage::projects::EventNameRow;
use serde_json::{Value, json};

pub(super) async fn list(request: &Scoped<'_>) -> Result<Response, ApiError> {
    let rows = request
        .repository
        .list_event_names(
            &request.session.digest,
            request.rule,
            request.org,
            request.project,
        )
        .await?;
    // Ingestion admits only schema-valid names; a row that is not one could not
    // be saved as a goal or step, so it is never offered.
    let items: Vec<Value> = rows
        .iter()
        .filter(|row| event_name_ok(&row.name))
        .map(view)
        .collect();
    Ok(Json(json!({ "items": items })).into_response())
}

fn view(row: &EventNameRow) -> Value {
    json!({
        "name": row.name,
        "events_7d": row.events_7d,
        "source_class": row.source_class,
    })
}
