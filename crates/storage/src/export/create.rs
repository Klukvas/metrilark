//! `createExport` in one transaction under `FOR UPDATE` of the organization
//! (owners, then the organization, then the project — the order of every
//! project write): admission, project state, restore pause, the caller's
//! request checks against the project, a repeat of a running job, the
//! storage budget, the organization limits, and only then the row.
use super::limits::{over_budget, retry_after, window};
use super::read::running_same;
use super::{ExportError, ExportView, PgExports};
use crate::projects::{ProjectError, diag_shared, guard};
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_control::authz::Rule;
use metrilark_identity::SessionDigest;
use uuid::Uuid;

/// What the request checks need of the project, read in the transaction
/// that writes the row: its zone, floors and the database clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportProject {
    pub timezone: String,
    pub agg_floor_date: Option<NaiveDate>,
    pub raw_floor_date: Option<NaiveDate>,
    pub now: DateTime<Utc>,
}

/// The job the request answers with; `created` is false for a repeat of a
/// running job with the same parameters, which spends no limit.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportCreated {
    pub view: ExportView,
    pub created: bool,
}

impl PgExports {
    /// `validate` turns the caller's request into the canonical `request`
    /// the row stores, or refuses it; it runs after the project is admitted.
    pub async fn create_export<E, F>(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        project: Uuid,
        validate: F,
    ) -> Result<ExportCreated, E>
    where
        E: From<ExportError>,
        F: FnOnce(&ExportProject) -> Result<serde_json::Value, E> + Send,
    {
        let mut tx = self.pool.begin().await.map_err(database)?;
        let caller = guard::enter(&mut tx, digest, rule, organization)
            .await
            .map_err(storage)?
            .caller;
        guard::project(&mut tx, organization, project)
            .await
            .map_err(storage)?;
        if diag_shared::reports_paused(&mut tx)
            .await
            .map_err(storage)?
        {
            return Err(storage(ProjectError::ReportsRestoring));
        }
        let facts = project_facts(&mut tx, organization, project)
            .await
            .map_err(storage)?;
        let request = validate(&facts.project)?;
        let same = running_same(&mut tx, organization, project, caller, &request)
            .await
            .map_err(storage)?;
        if let Some(view) = same {
            tx.commit().await.map_err(database)?;
            return Ok(ExportCreated {
                view,
                created: false,
            });
        }
        if over_budget(&mut tx).await.map_err(storage)? {
            return Err(ExportError::StorageBudget.into());
        }
        let rows = window(&mut tx, organization).await.map_err(storage)?;
        if let Some(retry_after) = retry_after(&rows, facts.project.now) {
            return Err(storage(ProjectError::RateLimited {
                retry_after,
                scope: "organization",
            }));
        }
        let view = insert(
            &mut tx,
            organization,
            project,
            facts.generation,
            caller,
            request,
        )
        .await
        .map_err(storage)?;
        tx.commit().await.map_err(database)?;
        Ok(ExportCreated {
            view,
            created: true,
        })
    }
}

fn storage<E: From<ExportError>>(error: ProjectError) -> E {
    ExportError::Project(error).into()
}

fn database<E: From<ExportError>>(error: sqlx::Error) -> E {
    storage(ProjectError::db(error))
}

struct ProjectFacts {
    project: ExportProject,
    generation: i64,
}

async fn project_facts(
    tx: &mut crate::auth::transaction::Tx<'_>,
    organization: Uuid,
    project: Uuid,
) -> Result<ProjectFacts, ProjectError> {
    let row=sqlx::query!("/*cp:export_project_facts*/ SELECT generation,timezone,agg_floor_date,raw_floor_date,now() AS server_now FROM public.project WHERE id=$1 AND organization_id=$2",project,organization).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.ok_or(ProjectError::NotFound)?;
    Ok(ProjectFacts {
        project: ExportProject {
            timezone: row.timezone.ok_or(ProjectError::Unavailable)?,
            agg_floor_date: row.agg_floor_date,
            raw_floor_date: row.raw_floor_date,
            now: row.server_now.ok_or(ProjectError::Unavailable)?,
        },
        generation: row.generation,
    })
}

/// The row is written before any object exists (ADR-0007 п. 9): `queued`,
/// no key, no object; the export job of 4-06 S11 takes it from here.
async fn insert(
    tx: &mut crate::auth::transaction::Tx<'_>,
    organization: Uuid,
    project: Uuid,
    generation: i64,
    caller: Uuid,
    request: serde_json::Value,
) -> Result<ExportView, ProjectError> {
    let row=sqlx::query!("/*cp:export_insert*/ INSERT INTO public.export (organization_id,project_id,generation,requested_by,request) VALUES ($1,$2,$3,$4,$5) RETURNING id,state,request,created_at",organization,project,generation,caller,request).fetch_one(&mut **tx).await.map_err(ProjectError::db)?;
    Ok(ExportView {
        id: row.id,
        project_id: project,
        state: row.state,
        request: row.request,
        plaintext_size: None,
        error_code: None,
        created_at: row.created_at,
        finished_at: None,
        expires_at: None,
    })
}
