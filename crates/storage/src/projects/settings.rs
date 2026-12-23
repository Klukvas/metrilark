use super::{ActorRef, PgProjects, ProjectError, SettingsPatch, SettingsView, audit, guard};
use crate::auth::transaction::Tx;
use metrilark_control::authz::Rule;
use metrilark_identity::SessionDigest;
use uuid::Uuid;

impl PgProjects {
    pub async fn get_project_settings(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
    ) -> Result<SettingsView, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        guard::project_read(&mut tx, org, project).await?;
        auth.step_up(rule)?;
        let result = view(&mut tx, project).await?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(result)
    }
    pub async fn update_project_settings(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        if_match: Option<i32>,
        patch: &SettingsPatch,
    ) -> Result<SettingsView, ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        guard::project(&mut tx, org, project).await?;
        auth.step_up(rule)?;
        let expected = if_match.ok_or(ProjectError::PreconditionRequired)?;
        let before = view(&mut tx, project).await?;
        if expected != before.config_version {
            return Err(ProjectError::VersionConflict);
        }
        let patch = patch.validated()?;
        let allow = patch
            .property_allowlist
            .as_ref()
            .unwrap_or(&before.property_allowlist);
        let deny = patch
            .property_denylist
            .as_ref()
            .unwrap_or(&before.property_denylist);
        let deleted_keys = deleted_and_tombstone_keys(&mut tx, project).await?;
        let explicitly_contains = |key: &String| {
            patch
                .property_allowlist
                .as_ref()
                .is_some_and(|list| list.contains(key))
                || patch
                    .property_denylist
                    .as_ref()
                    .is_some_and(|list| list.contains(key))
        };
        if deleted_keys.iter().any(explicitly_contains) {
            return Err(ProjectError::InvalidState);
        }
        if let Some(domains) = &patch.domains {
            replace_domains(&mut tx, project, domains).await?;
        }
        let templates = patch
            .path_templates
            .as_ref()
            .unwrap_or(&before.path_templates);
        let policy = patch
            .property_policy
            .as_deref()
            .unwrap_or(&before.property_policy);
        let blocked_events = patch
            .blocked_event_names
            .as_ref()
            .unwrap_or(&before.blocked_event_names);
        write_property_lists(
            &mut tx,
            project,
            templates,
            policy,
            deny,
            allow,
            blocked_events,
            auth.caller,
        )
        .await?;
        let result = view(&mut tx, project).await?;
        let fields = [
            ("domains", patch.domains.is_some()),
            ("path_templates", patch.path_templates.is_some()),
            ("property_policy", patch.property_policy.is_some()),
            ("property_denylist", patch.property_denylist.is_some()),
            ("property_allowlist", patch.property_allowlist.is_some()),
            ("blocked_event_names", patch.blocked_event_names.is_some()),
        ]
        .into_iter()
        .filter_map(|(name, supplied)| supplied.then_some(name))
        .collect();
        audit::record(
            &mut tx,
            org,
            auth.caller,
            audit::Action::SettingsUpdated {
                fields,
                config_version: result.config_version,
                property_policy: patch.property_policy.clone(),
            },
            project,
        )
        .await?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(result)
    }
}

/// Registry `deleted` keys plus settings tombstones — must not reappear on lists.
pub(super) async fn deleted_and_tombstone_keys(
    tx: &mut Tx<'_>,
    project: Uuid,
) -> Result<Vec<String>, ProjectError> {
    let deleted = sqlx::query!(
        "/*cp:projects_deleted_properties*/ SELECT key FROM public.property_key_registry WHERE project_id=$1 AND status='deleted'",
        project
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    let tombstones = sqlx::query!(
        "/*cp:projects_deleted_keys*/ SELECT deleted_property_keys FROM public.project_settings WHERE project_id=$1",
        project
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(ProjectError::db)?
    .deleted_property_keys;
    let mut keys: Vec<String> = deleted.into_iter().map(|r| r.key).collect();
    for key in tombstones {
        if !keys.iter().any(|k| k == &key) {
            keys.push(key);
        }
    }
    Ok(keys)
}

#[allow(clippy::too_many_arguments)] // single settings UPDATE keeps ETag bump atomic
pub(super) async fn write_property_lists(
    tx: &mut Tx<'_>,
    project: Uuid,
    path_templates: &[String],
    property_policy: &str,
    property_denylist: &[String],
    property_allowlist: &[String],
    blocked_event_names: &[String],
    updated_by: Uuid,
) -> Result<(), ProjectError> {
    sqlx::query!(
        "/*cp:projects_settings_update*/ UPDATE public.project_settings SET config_version=config_version+1,path_templates=$2,property_policy=$3,property_denylist=$4,property_allowlist=$5,blocked_event_names=$6,updated_at=now(),updated_by=$7 WHERE project_id=$1",
        project,
        path_templates,
        property_policy,
        property_denylist,
        property_allowlist,
        blocked_event_names,
        updated_by
    )
    .execute(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    Ok(())
}

pub(super) async fn replace_domains(
    tx: &mut Tx<'_>,
    project: Uuid,
    domains: &[String],
) -> Result<(), ProjectError> {
    sqlx::query!(
        "/*cp:projects_domains_delete*/ DELETE FROM public.project_domain WHERE project_id=$1",
        project
    )
    .execute(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    for domain in domains {
        sqlx::query!("/*cp:projects_domain_insert*/ INSERT INTO public.project_domain (project_id,hostname) VALUES ($1,$2) ON CONFLICT (project_id,hostname) DO NOTHING",project,domain).execute(&mut **tx).await.map_err(ProjectError::db)?;
    }
    Ok(())
}
pub(super) async fn view(tx: &mut Tx<'_>, project: Uuid) -> Result<SettingsView, ProjectError> {
    let row=sqlx::query!("/*cp:projects_settings_view*/ SELECT config_version,path_templates,property_policy,property_denylist,property_allowlist,blocked_event_names,updated_at,updated_by FROM public.project_settings WHERE project_id=$1",project).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.ok_or(ProjectError::NotFound)?;
    let domains=sqlx::query!("/*cp:projects_domains_view*/ SELECT hostname FROM public.project_domain WHERE project_id=$1 ORDER BY hostname",project).fetch_all(&mut **tx).await.map_err(ProjectError::db)?.into_iter().map(|r|r.hostname).collect();
    let updated_by = if let Some(id) = row.updated_by {
        let user = sqlx::query!(
            "/*cp:projects_actor*/ SELECT state,name FROM public.user WHERE id=$1",
            id
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(ProjectError::db)?
        .ok_or(ProjectError::Unavailable)?;
        let held = crate::auth::transaction::held(tx, id).await?;
        let deleted = user.state != "active" || held;
        Some(ActorRef {
            id,
            name: if deleted { None } else { user.name },
            user_deleted: deleted,
        })
    } else {
        None
    };
    Ok(SettingsView {
        config_version: row.config_version,
        domains,
        path_templates: row.path_templates,
        property_policy: row.property_policy,
        property_denylist: row.property_denylist,
        property_allowlist: row.property_allowlist,
        blocked_event_names: row.blocked_event_names,
        updated_at: row.updated_at,
        updated_by,
    })
}
