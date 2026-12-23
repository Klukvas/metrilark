//! Approve / deny property keys (3-04 S5) — settings lists + registry status.

use super::{PgProjects, ProjectError, SettingsView, audit, guard, settings};
use metrilark_control::authz::Rule;
use metrilark_control::property_key::{self, PropertyKeyDecision};
use metrilark_identity::SessionDigest;
use uuid::Uuid;

impl PgProjects {
    pub async fn approve_property_key(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        key: &str,
    ) -> Result<SettingsView, ProjectError> {
        self.decide_property_key(digest, rule, org, project, key, true)
            .await
    }

    pub async fn deny_property_key(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        key: &str,
    ) -> Result<SettingsView, ProjectError> {
        self.decide_property_key(digest, rule, org, project, key, false)
            .await
    }

    async fn decide_property_key(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        key: &str,
        approve: bool,
    ) -> Result<SettingsView, ProjectError> {
        if !property_key::property_key_ok(key) {
            return Err(ProjectError::Validation {
                path: "path.property_key".into(),
                code: "invalid_format",
            });
        }
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        guard::project(&mut tx, org, project).await?;
        auth.step_up(rule)?;

        let before = settings::view(&mut tx, project).await?;
        let status_row = sqlx::query!(
            "/*cp:projects_property_key_status_read*/ SELECT status FROM public.property_key_registry WHERE project_id=$1 AND key=$2",
            project,
            key
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        let status = status_row.as_ref().map(|r| r.status.as_str());
        let decision = if approve {
            property_key::approve(
                key,
                status,
                &before.property_policy,
                &before.property_allowlist,
                &before.property_denylist,
            )
        } else {
            property_key::deny(
                key,
                status,
                &before.property_allowlist,
                &before.property_denylist,
            )
        };
        let (allowlist, denylist, registry_status) = match decision {
            PropertyKeyDecision::InvalidState => return Err(ProjectError::InvalidState),
            PropertyKeyDecision::Apply {
                allowlist,
                denylist,
                registry_status,
            } => (allowlist, denylist, registry_status),
        };

        let blocked = settings::deleted_and_tombstone_keys(&mut tx, project).await?;
        if blocked.iter().any(|k| k == key) {
            return Err(ProjectError::InvalidState);
        }

        let lists_unchanged =
            allowlist == before.property_allowlist && denylist == before.property_denylist;
        let status_unchanged = match registry_status {
            Some(next) => status == Some(next),
            None => true,
        };
        // OpenAPI idempotency: unchanged lists+status must not bump config_version.
        if lists_unchanged && status_unchanged {
            tx.commit().await.map_err(ProjectError::db)?;
            return Ok(before);
        }

        if !lists_unchanged {
            settings::write_property_lists(
                &mut tx,
                project,
                &before.path_templates,
                &before.property_policy,
                &denylist,
                &allowlist,
                &before.blocked_event_names,
                auth.caller,
            )
            .await?;
        }

        if let Some(next) = registry_status
            && status != Some(next)
        {
            sqlx::query!(
                "/*cp:projects_property_key_status*/ UPDATE public.property_key_registry SET status=$3 WHERE project_id=$1 AND key=$2 AND status IS DISTINCT FROM 'deleted'",
                project,
                key,
                next
            )
            .execute(&mut *tx)
            .await
            .map_err(ProjectError::db)?;
        }

        let result = settings::view(&mut tx, project).await?;
        if !lists_unchanged {
            audit::record(
                &mut tx,
                org,
                auth.caller,
                audit::Action::SettingsUpdated {
                    fields: vec!["property_allowlist", "property_denylist"],
                    config_version: result.config_version,
                    property_policy: None,
                },
                project,
            )
            .await?;
        }
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(result)
    }
}
