use crate::dto::typeid;
use metrilark_storage::projects::{EnvironmentView, ProjectView, SettingsView};
use serde_json::{Value, json};

pub fn project(view: &ProjectView) -> Value {
    json!({
        "id":typeid("prj",view.id), "organization_id":typeid("org",view.organization_id),
        "name":view.name, "timezone":view.timezone,
        "primary_goal_id":view.primary_goal_id.map(|id| typeid("goal", id)),
        "timezone_change":view.timezone_change.as_ref().map(|c| json!({"timezone":c.timezone,"effective_at":c.effective_at})),
        "lifecycle_state":view.lifecycle_state, "created_at":view.created_at,
        "deletion":view.deletion.as_ref().map(|d| json!({"state":view.lifecycle_state,"requested_at":d.requested_at,"purge_after":d.purge_after,"cancel_pending_at":d.cancel_pending_at})),
        "registry_hold":view.held_at.map(|at| json!({"held_at":at})),
    })
}
pub fn environment(view: &EnvironmentView) -> Value {
    json!({"name":view.name,"public_id":view.public_id,"hostname_filter_enabled":view.hostname_filter_enabled,
        "previous_public_id":view.previous_public_id.as_ref().map(|p| json!({"public_id":p.public_id,"valid_until":p.valid_until}))})
}
pub fn settings(view: &SettingsView) -> Value {
    json!({"config_version":view.config_version,"domains":view.domains,"path_templates":view.path_templates,
        "property_policy":view.property_policy,"property_denylist":view.property_denylist,"property_allowlist":view.property_allowlist,
        "blocked_event_names":view.blocked_event_names,
        "updated_at":view.updated_at,"updated_by":view.updated_by.as_ref().map(|a| json!({"kind":"user","user_id":typeid("usr",a.id),"name":a.name,"user_deleted":a.user_deleted}))})
}
