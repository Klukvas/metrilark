//! Closed audit actions; identifiers and field names only, never input values.
use super::ProjectError;
use crate::auth::transaction::Tx;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Debug)]
pub(super) enum Action {
    Created,
    SettingsUpdated {
        fields: Vec<&'static str>,
        config_version: i32,
        property_policy: Option<String>,
    },
    Updated(Vec<&'static str>),
    HostnameFilterChanged,
    PublicIdRotated,
    KeyCreated(Value),
    KeyRevoked,
}
impl Action {
    fn name(&self) -> &'static str {
        match self {
            Self::Created => "project.created",
            Self::SettingsUpdated { .. } => "project.settings_updated",
            Self::Updated(_) => "project.updated",
            Self::HostnameFilterChanged => "environment.hostname_filter_changed",
            Self::PublicIdRotated => "public_id.rotated",
            Self::KeyCreated(_) => "key.created",
            Self::KeyRevoked => "key.revoked",
        }
    }
    fn target_type(&self) -> &'static str {
        match self {
            Self::Created | Self::Updated(_) | Self::SettingsUpdated { .. } => "project",
            Self::KeyCreated(_) | Self::KeyRevoked => "backend_key",
            _ => "environment",
        }
    }
    fn details(&self) -> Value {
        match self {
            Self::SettingsUpdated {
                fields,
                config_version,
                property_policy,
            } => {
                let mut details = json!({"fields": fields, "config_version": config_version});
                if let Some(policy) = property_policy {
                    details["property_policy"] = json!(policy);
                }
                details
            }
            Self::Updated(fields) => json!({"fields":fields}),
            Self::KeyCreated(details) => details.clone(),
            _ => json!({}),
        }
    }
}
pub(super) async fn record(
    tx: &mut Tx<'_>,
    org: Uuid,
    caller: Uuid,
    action: Action,
    target: Uuid,
) -> Result<(), ProjectError> {
    sqlx::query!("/*cp:projects_audit_insert*/ INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id,details) VALUES ($1,'user',$2,$3,$4,$5,$6)",org,caller,action.name(),action.target_type(),target,action.details()).execute(&mut **tx).await.map_err(ProjectError::db)?;
    Ok(())
}
