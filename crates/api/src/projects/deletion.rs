use super::Scoped;
use crate::{dto, error::ApiError, http::App};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_storage::projects::{ProjectDeletionView, PropertyDeletionView};
use metrilark_storage::tenancy::{AuditActor, Requested};
use serde_json::{Value, json};

pub(super) fn is_operation(name: &str) -> bool {
    matches!(
        name,
        "requestProjectDeletion"
            | "getProjectDeletion"
            | "cancelProjectDeletion"
            | "requestPropertyDeletion"
            | "getPropertyDeletion"
    )
}

pub(super) async fn run(
    app: &App,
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
        "requestProjectDeletion" => {
            let (view, created) = repository
                .request_project_deletion(digest, rule, *org, *project)
                .await?;
            let status = if created == Requested::Created {
                StatusCode::ACCEPTED
            } else {
                StatusCode::OK
            };
            Ok((status, Json(deletion(&view))).into_response())
        }
        "getProjectDeletion" => Ok(Json(deletion(
            &repository
                .project_deletion(digest, rule, *org, *project)
                .await?,
        ))
        .into_response()),
        "cancelProjectDeletion" => Ok(Json(deletion(
            &repository
                .cancel_project_deletion(digest, rule, *org, *project, app.copy.clone())
                .await?,
        ))
        .into_response()),
        "requestPropertyDeletion" => {
            // Object/state before body and step-up, as for ordinary settings.
            let object_rule = metrilark_control::authz::Rule {
                step_up: metrilark_control::authz::StepUp::Never,
                ..**rule
            };
            repository
                .get_project(digest, &object_rule, *org, *project)
                .await?;
            let keys = keys(body)?;
            let view = repository
                .request_property_deletion(digest, rule, *org, *project, &keys)
                .await?;
            Ok((StatusCode::ACCEPTED, Json(property(&view))).into_response())
        }
        "getPropertyDeletion" => {
            let id = segments
                .get(8)
                .and_then(|s| dto::parse_id("pdl", s))
                .unwrap_or_default();
            Ok(Json(property(
                &repository
                    .property_deletion(digest, rule, *org, *project, id)
                    .await?,
            ))
            .into_response())
        }
        _ => Err(super::not_found()),
    }
}

fn keys(body: &[u8]) -> Result<Vec<String>, ApiError> {
    let value: Value = dto::parse(body)?;
    let object = value
        .as_object()
        .ok_or_else(|| ApiError::field("/", "invalid"))?;
    if object.len() != 1 || !object.contains_key("keys") {
        return Err(ApiError::field("/", "invalid"));
    }
    let keys: Vec<String> = serde_json::from_value(object["keys"].clone())
        .map_err(|_| ApiError::field("/keys", "invalid"))?;
    Ok(keys)
}

fn actor(actor: &AuditActor) -> Value {
    json!({"kind":"user","user_id":dto::typeid("usr",actor.user_id),"name":actor.name,"user_deleted":actor.deleted})
}

fn deletion(view: &ProjectDeletionView) -> Value {
    let d = &view.deletion;
    json!({"target":{"type":"project","id":dto::typeid("prj",view.project)},"state":d.state,
        "requested_at":d.requested_at,"requested_by":d.requested_by.as_ref().map_or_else(||json!({"kind":"system"}),actor),
        "purge_after":d.purge_after,"cancel_pending_at":d.cancel_pending_at,"fenced_at":d.fenced_at,
        "live_purge_deadline":d.live_purge_deadline(),"completed_at":null,"backups_expire_by":d.backups_expire_by()})
}
fn property(view: &PropertyDeletionView) -> Value {
    json!({"id":dto::typeid("pdl",view.id),"project_id":dto::typeid("prj",view.project),"keys":view.keys,
        "state":view.state,"requested_at":view.requested_at,"requested_by":actor(&view.requested_by),
        "live_purge_deadline":view.live_purge_deadline(),"completed_at":view.completed_at,"backups_expire_by":view.backups_expire_by()})
}
