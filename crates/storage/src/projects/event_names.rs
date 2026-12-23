//! Event-name suggestions for the goal/funnel editor (3-05 S5, ADR-0006 п. 8).
//!
//! `event_name_registry` is project-wide: the registry job folds production
//! and staging into one row per name, so the list has no environment.
use super::{PgProjects, ProjectError, guard};
use metrilark_control::{authz::Rule, goal::EVENT_NAME_SUGGESTIONS};
use metrilark_identity::SessionDigest;
use uuid::Uuid;

/// One registry name offered by the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventNameRow {
    pub name: String,
    pub events_7d: i64,
    pub source_class: String,
}

impl PgProjects {
    /// Top names by `events_7d` (ties by name), without probable identifiers
    /// and without `pageview`, which a goal or step `event` match cannot name.
    pub async fn list_event_names(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
    ) -> Result<Vec<EventNameRow>, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        guard::project_read(&mut tx, org, project).await?;
        auth.step_up(rule)?;
        let rows = sqlx::query!(
            "/*cp:projects_event_names_top*/ SELECT name,events_7d,source_class FROM public.event_name_registry WHERE project_id=$1 AND NOT probable_identifier AND name<>'pageview' ORDER BY events_7d DESC,name LIMIT $2",
            project,
            EVENT_NAME_SUGGESTIONS
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(rows
            .into_iter()
            .map(|r| EventNameRow {
                name: r.name,
                events_7d: r.events_7d,
                source_class: r.source_class,
            })
            .collect())
    }
}
