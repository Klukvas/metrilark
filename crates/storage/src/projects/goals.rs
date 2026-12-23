//! Goal CRUD (3-05 S2). Definitions stored as OpenAPI-shaped jsonb `{name, match}`.
use super::{PgProjects, ProjectError, ReportReader, guard};
use crate::auth::transaction::Tx;
use chrono::{DateTime, Utc};
use metrilark_control::{
    authz::Rule,
    goal::{GOAL_LIMIT, GoalInput, StepKind},
};
use metrilark_identity::SessionDigest;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct GoalView {
    pub id: Uuid,
    pub name: String,
    pub match_: Value,
    pub created_at: DateTime<Utc>,
}

impl PgProjects {
    pub async fn list_goals<'r>(
        &self,
        reader: impl Into<ReportReader<'r>>,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
    ) -> Result<Vec<GoalView>, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        guard::enter_report(&mut tx, reader.into(), rule, org, project).await?;
        let rows = sqlx::query!(
            "/*cp:projects_goals_list*/ SELECT id,definition,created_at FROM public.goal WHERE project_id=$1 ORDER BY created_at,id LIMIT 100",
            project
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        let items = rows
            .into_iter()
            .map(|row| view_from_row(row.id, row.definition, row.created_at))
            .collect::<Result<Vec<_>, _>>()?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(items)
    }

    pub async fn create_goal(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        input: &GoalInput,
    ) -> Result<GoalView, ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        guard::project(&mut tx, org, project).await?;
        input.validate()?;
        auth.step_up(rule)?;
        let count = sqlx::query!(
            "/*cp:projects_goals_count*/ SELECT id FROM public.goal WHERE project_id=$1",
            project
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        if count.len() >= GOAL_LIMIT {
            return Err(ProjectError::LimitExceeded);
        }
        let definition = definition_json(input);
        let row = match sqlx::query!(
            "/*cp:projects_goal_insert*/ INSERT INTO public.goal (project_id,definition) VALUES ($1,$2) RETURNING id,definition,created_at",
            project,
            definition
        )
        .fetch_one(&mut *tx)
        .await
        {
            Ok(row) => row,
            Err(error)
                if error
                    .as_database_error()
                    .is_some_and(|e| e.is_unique_violation()) =>
            {
                return Err(ProjectError::AlreadyExists);
            }
            Err(error) => return Err(ProjectError::db(error)),
        };
        let view = view_from_row(row.id, row.definition, row.created_at)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(view)
    }

    pub async fn update_goal(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        goal: Uuid,
        name: &str,
    ) -> Result<GoalView, ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        guard::project(&mut tx, org, project).await?;
        // Name-only rename (match immutable per OpenAPI updateGoal / NamePatch).
        let chars = name.chars().count();
        if chars == 0 || chars > 100 {
            return Err(ProjectError::Validation {
                path: "/name".into(),
                code: if chars == 0 { "required" } else { "too_long" },
            });
        }
        auth.step_up(rule)?;
        let existing = sqlx::query!(
            "/*cp:projects_goal_get*/ SELECT id,definition,created_at FROM public.goal WHERE id=$1 AND project_id=$2",
            goal,
            project
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(ProjectError::db)?
        .ok_or(ProjectError::NotFound)?;
        let mut definition = existing.definition;
        if let Some(obj) = definition.as_object_mut() {
            obj.insert("name".into(), json!(name));
        } else {
            return Err(ProjectError::Unavailable);
        }
        let row = sqlx::query!(
            "/*cp:projects_goal_rename*/ UPDATE public.goal SET definition=$3,updated_at=now() WHERE id=$1 AND project_id=$2 RETURNING id,definition,created_at",
            goal,
            project,
            definition
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        let view = view_from_row(row.id, row.definition, row.created_at)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(view)
    }

    pub async fn delete_goal(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        goal: Uuid,
    ) -> Result<(), ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        guard::project(&mut tx, org, project).await?;
        auth.step_up(rule)?;
        let result = sqlx::query!(
            "/*cp:projects_goal_delete*/ DELETE FROM public.goal WHERE id=$1 AND project_id=$2",
            goal,
            project
        )
        .execute(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        if result.rows_affected() != 1 {
            return Err(ProjectError::NotFound);
        }
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(())
    }
}

fn definition_json(input: &GoalInput) -> Value {
    let mut match_obj = serde_json::Map::new();
    match input.match_.kind {
        StepKind::Pageview => {
            match_obj.insert("type".into(), json!("pageview"));
            match_obj.insert(
                "path".into(),
                json!(input.match_.path.as_deref().unwrap_or("/")),
            );
        }
        StepKind::Event => {
            match_obj.insert("type".into(), json!("event"));
            match_obj.insert(
                "name".into(),
                json!(input.match_.name.as_deref().unwrap_or("")),
            );
            if let Some(class) = &input.match_.source_class {
                match_obj.insert("source_class".into(), json!(class.as_str()));
            }
        }
    }
    json!({
        "name": input.name,
        "match": Value::Object(match_obj),
    })
}

fn view_from_row(
    id: Uuid,
    definition: Value,
    created_at: DateTime<Utc>,
) -> Result<GoalView, ProjectError> {
    let name = definition
        .get("name")
        .and_then(Value::as_str)
        .ok_or(ProjectError::Unavailable)?
        .to_owned();
    let match_ = definition
        .get("match")
        .cloned()
        .ok_or(ProjectError::Unavailable)?;
    Ok(GoalView {
        id,
        name,
        match_,
        created_at,
    })
}

pub(super) async fn goal_match_is_trusted_server(
    tx: &mut Tx<'_>,
    project: Uuid,
    goal: Uuid,
) -> Result<Option<bool>, ProjectError> {
    let row = sqlx::query!(
        "/*cp:projects_goal_match_class*/ SELECT definition FROM public.goal WHERE id=$1 AND project_id=$2",
        goal,
        project
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let match_ = row.definition.get("match");
    let kind = match_.and_then(|m| m.get("type")).and_then(Value::as_str);
    let class = match_
        .and_then(|m| m.get("source_class"))
        .and_then(Value::as_str);
    Ok(Some(
        kind == Some("event") && class == Some("trusted_server"),
    ))
}
