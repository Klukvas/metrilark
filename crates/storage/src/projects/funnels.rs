//! Funnel CRUD (3-05 S2). Definitions stored as OpenAPI-shaped jsonb `{name, steps, window}`.
use super::{PgProjects, ProjectError, guard};
use chrono::{DateTime, Utc};
use metrilark_control::{
    authz::Rule,
    goal::{FUNNEL_LIMIT, FunnelInput, FunnelWindow, StepKind},
};
use metrilark_identity::SessionDigest;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct FunnelView {
    pub id: Uuid,
    pub name: String,
    pub steps: Value,
    pub window: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl PgProjects {
    pub async fn list_funnels(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
    ) -> Result<Vec<FunnelView>, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        guard::project_read(&mut tx, org, project).await?;
        auth.step_up(rule)?;
        let rows = sqlx::query!(
            "/*cp:projects_funnels_list*/ SELECT id,definition,created_at,updated_at FROM public.funnel WHERE project_id=$1 ORDER BY created_at,id LIMIT 50",
            project
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        let items = rows
            .into_iter()
            .map(|row| view_from_row(row.id, row.definition, row.created_at, row.updated_at))
            .collect::<Result<Vec<_>, _>>()?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(items)
    }

    pub async fn get_funnel(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        funnel: Uuid,
    ) -> Result<FunnelView, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        guard::project_read(&mut tx, org, project).await?;
        auth.step_up(rule)?;
        let row = sqlx::query!(
            "/*cp:projects_funnel_get*/ SELECT id,definition,created_at,updated_at FROM public.funnel WHERE id=$1 AND project_id=$2",
            funnel,
            project
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(ProjectError::db)?
        .ok_or(ProjectError::NotFound)?;
        let view = view_from_row(row.id, row.definition, row.created_at, row.updated_at)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(view)
    }

    pub async fn create_funnel(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        input: &FunnelInput,
    ) -> Result<FunnelView, ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        guard::project(&mut tx, org, project).await?;
        input.validate()?;
        auth.step_up(rule)?;
        let count = sqlx::query!(
            "/*cp:projects_funnels_count*/ SELECT id FROM public.funnel WHERE project_id=$1",
            project
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        if count.len() >= FUNNEL_LIMIT {
            return Err(ProjectError::LimitExceeded);
        }
        let definition = definition_json(input);
        let row = sqlx::query!(
            "/*cp:projects_funnel_insert*/ INSERT INTO public.funnel (project_id,definition) VALUES ($1,$2) RETURNING id,definition,created_at,updated_at",
            project,
            definition
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        let view = view_from_row(row.id, row.definition, row.created_at, row.updated_at)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(view)
    }

    pub async fn update_funnel(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        funnel: Uuid,
        patch: FunnelPatch,
    ) -> Result<FunnelView, ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        guard::project(&mut tx, org, project).await?;
        auth.step_up(rule)?;
        let existing = sqlx::query!(
            "/*cp:projects_funnel_get_for_update*/ SELECT id,definition,created_at,updated_at FROM public.funnel WHERE id=$1 AND project_id=$2 FOR UPDATE",
            funnel,
            project
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(ProjectError::db)?
        .ok_or(ProjectError::NotFound)?;
        let current = view_from_row(
            existing.id,
            existing.definition.clone(),
            existing.created_at,
            existing.updated_at,
        )?;
        let name = patch.name.unwrap_or(current.name);
        let window = patch
            .window
            .unwrap_or_else(|| FunnelWindow::parse(&current.window).unwrap_or_default());
        let steps = if let Some(steps) = patch.steps {
            steps
        } else {
            parse_steps(&current.steps)?
        };
        let input = FunnelInput {
            name,
            steps,
            window,
        };
        input.validate()?;
        let definition = definition_json(&input);
        let row = sqlx::query!(
            "/*cp:projects_funnel_update*/ UPDATE public.funnel SET definition=$3,updated_at=now() WHERE id=$1 AND project_id=$2 RETURNING id,definition,created_at,updated_at",
            funnel,
            project,
            definition
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        let view = view_from_row(row.id, row.definition, row.created_at, row.updated_at)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(view)
    }

    pub async fn delete_funnel(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        funnel: Uuid,
    ) -> Result<(), ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        guard::project(&mut tx, org, project).await?;
        auth.step_up(rule)?;
        let result = sqlx::query!(
            "/*cp:projects_funnel_delete*/ DELETE FROM public.funnel WHERE id=$1 AND project_id=$2",
            funnel,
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

#[derive(Debug, Clone, Default)]
pub struct FunnelPatch {
    pub name: Option<String>,
    pub steps: Option<Vec<metrilark_control::goal::StepMatch>>,
    pub window: Option<FunnelWindow>,
}

fn definition_json(input: &FunnelInput) -> Value {
    let steps: Vec<Value> = input
        .steps
        .iter()
        .map(|step| {
            let mut obj = serde_json::Map::new();
            match step.kind {
                StepKind::Pageview => {
                    obj.insert("type".into(), json!("pageview"));
                    obj.insert("path".into(), json!(step.path.as_deref().unwrap_or("/")));
                }
                StepKind::Event => {
                    obj.insert("type".into(), json!("event"));
                    obj.insert("name".into(), json!(step.name.as_deref().unwrap_or("")));
                    if let Some(class) = &step.source_class {
                        obj.insert("source_class".into(), json!(class.as_str()));
                    }
                }
            }
            Value::Object(obj)
        })
        .collect();
    json!({
        "name": input.name,
        "steps": steps,
        "window": input.window.as_str(),
    })
}

fn view_from_row(
    id: Uuid,
    definition: Value,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
) -> Result<FunnelView, ProjectError> {
    let name = definition
        .get("name")
        .and_then(Value::as_str)
        .ok_or(ProjectError::Unavailable)?
        .to_owned();
    let steps = definition
        .get("steps")
        .cloned()
        .ok_or(ProjectError::Unavailable)?;
    let window = definition
        .get("window")
        .and_then(Value::as_str)
        .ok_or(ProjectError::Unavailable)?
        .to_owned();
    Ok(FunnelView {
        id,
        name,
        steps,
        window,
        created_at,
        updated_at,
    })
}

fn parse_steps(value: &Value) -> Result<Vec<metrilark_control::goal::StepMatch>, ProjectError> {
    let arr = value.as_array().ok_or(ProjectError::Unavailable)?;
    arr.iter()
        .map(|item| {
            let kind = item
                .get("type")
                .and_then(Value::as_str)
                .ok_or(ProjectError::Unavailable)?;
            match kind {
                "pageview" => Ok(metrilark_control::goal::StepMatch {
                    kind: StepKind::Pageview,
                    path: item.get("path").and_then(Value::as_str).map(str::to_owned),
                    name: None,
                    source_class: None,
                }),
                "event" => Ok(metrilark_control::goal::StepMatch {
                    kind: StepKind::Event,
                    path: None,
                    name: item.get("name").and_then(Value::as_str).map(str::to_owned),
                    source_class: item
                        .get("source_class")
                        .and_then(Value::as_str)
                        .and_then(metrilark_control::goal::SourceClass::parse),
                }),
                _ => Err(ProjectError::Unavailable),
            }
        })
        .collect()
}
