//! `control_plane_purge` (ADR-0007 п. 12, 4-06 S19): in one transaction the
//! entity's child rows go, the names and the zone of its projects, the
//! organization's name and the `name`/`created_by` of its backend keys are
//! nulled; the keys stay revoked and the tombstones stay. The environments'
//! pause is cleared atomically, all three columns (data model, privacy
//! purge). Repeating it is a no-op; an unconfirmed registry hold stops it.
use super::RunnerDbError;
use super::exports_purge::entity;
use super::jobs::{OpenJob, held, holds};
use sqlx::Acquire;
use uuid::Uuid;

type Tx<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpPurge {
    Held,
    Done,
    /// Everything else is gone; a letter or token was written for an
    /// invitation after this cycle removed them, so the next cycle (a
    /// minute later) removes it and finishes.
    InvitationsReferenced,
}

pub async fn purge(pool: &sqlx::PgPool, job: &OpenJob) -> Result<CpPurge, RunnerDbError> {
    if held(job, &holds(pool).await?) {
        return Ok(CpPurge::Held);
    }
    if job.kind == super::jobs::JobKind::PropertyKeys {
        return redact_filters(pool, job).await;
    }
    let (organization, project) = entity(job)?;
    let mut tx = pool.begin().await.map_err(RunnerDbError::Database)?;
    let projects = match project {
        Some(project) => vec![project],
        None => organization_projects(&mut tx, organization).await?,
    };
    projects_rows(&mut tx, &projects).await?;
    let outcome = match project {
        Some(_) => CpPurge::Done,
        None => organization_rows(&mut tx, job.id, organization).await?,
    };
    tx.commit().await.map_err(RunnerDbError::Database)?;
    Ok(outcome)
}

#[rustfmt::skip]
async fn organization_projects(tx: &mut Tx<'_>, organization: Uuid) -> Result<Vec<Uuid>, RunnerDbError> {
    let rows = sqlx::query!("/*cp:runner_purge_projects*/ SELECT id FROM public.project WHERE organization_id=$1",organization).fetch_all(&mut **tx).await.map_err(RunnerDbError::Database)?;
    Ok(rows.into_iter().map(|row| row.id).collect())
}

/// Every table of the list keyed by project, then the projects themselves.
#[rustfmt::skip]
async fn projects_rows(tx: &mut Tx<'_>, ids: &[Uuid]) -> Result<(), RunnerDbError> {
    let db = RunnerDbError::Database;
    // The primary goal points at a goal row: it goes before the goals.
    sqlx::query!("/*cp:runner_purge_project*/ UPDATE public.project SET name=NULL,timezone=NULL,timezone_next=NULL,timezone_switch_at=NULL,timezone_floor_date=NULL,timezone_floor_day_start=NULL,timezone_effective_at=NULL,primary_goal_id=NULL WHERE id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_environment_pause*/ UPDATE public.environment SET ingest_paused_at=NULL,ingest_pause_reason=NULL,paused_by=NULL WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    let environments: Vec<Uuid> = sqlx::query!("/*cp:runner_purge_environments*/ SELECT id FROM public.environment WHERE project_id=ANY($1)",ids).fetch_all(&mut **tx).await.map_err(db)?.into_iter().map(|row| row.id).collect();
    sqlx::query!("/*cp:runner_purge_backend_key*/ UPDATE public.backend_key SET name=NULL,created_by=NULL WHERE environment_id=ANY($1)",&environments[..]).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_funnel*/ DELETE FROM public.funnel WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_goal*/ DELETE FROM public.goal WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_project_domain*/ DELETE FROM public.project_domain WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_property_key_registry*/ DELETE FROM public.property_key_registry WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_project_settings*/ DELETE FROM public.project_settings WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_frozen_day_digest*/ DELETE FROM public.frozen_day_digest WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_data_gaps*/ DELETE FROM public.data_gaps WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_diagnostic_token*/ DELETE FROM public.diagnostic_token WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_export*/ DELETE FROM public.export WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_sdk_version_seen*/ DELETE FROM public.sdk_version_seen WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_ingest_outcome_hourly*/ DELETE FROM public.ingest_outcome_hourly WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_ingest_last*/ DELETE FROM public.ingest_last WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_event_name_registry*/ DELETE FROM public.event_name_registry WHERE project_id=ANY($1)",ids).execute(&mut **tx).await.map_err(db)?;
    Ok(())
}

/// The organization's own rows: members, invitations, exports, quota state.
#[rustfmt::skip]
async fn organization_rows(tx: &mut Tx<'_>, job: Uuid, organization: Uuid) -> Result<CpPurge, RunnerDbError> {
    let db = RunnerDbError::Database;
    sqlx::query!("/*cp:runner_purge_organization*/ UPDATE public.organization SET name=NULL WHERE id=$1",organization).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_membership*/ DELETE FROM public.membership WHERE organization_id=$1",organization).execute(&mut **tx).await.map_err(db)?;
    let invitations = invitations(tx, job, organization).await?;
    sqlx::query!("/*cp:runner_purge_organization_export*/ DELETE FROM public.export WHERE organization_id=$1",organization).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_quota_state_project*/ DELETE FROM public.quota_state_project WHERE organization_id=$1",organization).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_quota_state*/ DELETE FROM public.quota_state WHERE organization_id=$1",organization).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_quota_notice*/ DELETE FROM public.quota_notice WHERE organization_id=$1",organization).execute(&mut **tx).await.map_err(db)?;
    sqlx::query!("/*cp:runner_purge_quota_window_close*/ DELETE FROM public.quota_window_close WHERE organization_id=$1",organization).execute(&mut **tx).await.map_err(db)?;
    Ok(invitations)
}

/// The invitations' tokens and letters (`ON DELETE RESTRICT` children) go
/// first, through the job-scoped owner function: the runner has no grant on
/// those tables, which also hold other users' tokens and mail. In a
/// savepoint: a letter written for an invitation meanwhile must not undo the
/// rest; the next cycle removes it.
#[rustfmt::skip]
async fn invitations(tx: &mut Tx<'_>, job: Uuid, organization: Uuid) -> Result<CpPurge, RunnerDbError> {
    let mut savepoint = tx.begin().await.map_err(RunnerDbError::Database)?;
    sqlx::query!("/*cp:runner_purge_invitation_mail*/ SELECT public.invitation_mail_purge($1) AS removed",job).fetch_one(&mut *savepoint).await.map_err(RunnerDbError::Database)?;
    let deleted = sqlx::query!("/*cp:runner_purge_invitation*/ DELETE FROM public.invitation WHERE organization_id=$1",organization).execute(&mut *savepoint).await;
    match deleted {
        Ok(_) => {
            savepoint.commit().await.map_err(RunnerDbError::Database)?;
            Ok(CpPurge::Done)
        }
        Err(error) if is_still_referenced(&error) => {
            savepoint.rollback().await.map_err(RunnerDbError::Database)?;
            Ok(CpPurge::InvitationsReferenced)
        }
        Err(error) => Err(RunnerDbError::Database(error)),
    }
}

/// `ON DELETE RESTRICT` raises 23001, `NO ACTION` 23503: both mean a child
/// row appeared after this cycle removed the children.
fn is_still_referenced(error: &sqlx::Error) -> bool {
    error.as_database_error().is_some_and(|error| {
        error.is_foreign_key_violation() || error.code().as_deref() == Some(RESTRICT_VIOLATION)
    })
}

const RESTRICT_VIOLATION: &str = "23001";

/// A restored export or an already expired row can still hold a filter
/// value. Clear only the deleted keys, without touching unrelated filters,
/// datasets or the encryption state. The independent verifier checks all three.
async fn redact_filters(pool: &sqlx::PgPool, job: &OpenJob) -> Result<CpPurge, RunnerDbError> {
    let project = job.project_id.ok_or(RunnerDbError::UnknownValue)?;
    let db = RunnerDbError::Database;
    let mut tx = pool.begin().await.map_err(db)?;
    let keys=sqlx::query!("/*cp:runner_redact_job*/ SELECT property_keys FROM public.deletion_job WHERE id=$1 AND project_id=$2 AND organization_id=$3 AND kind='property_keys' AND state='deleting.purging' FOR UPDATE",job.id,project,job.organization_id)
        .fetch_optional(&mut *tx).await.map_err(db)?
        .and_then(|row|row.property_keys)
        .filter(|keys|!keys.is_empty() && *keys==job.property_keys)
        .ok_or(RunnerDbError::UnknownValue)?;
    let rows=sqlx::query!("/*cp:runner_redact_rows*/ SELECT id,request FROM public.export WHERE project_id=$1 ORDER BY id FOR UPDATE",project)
        .fetch_all(&mut *tx).await.map_err(db)?;
    for mut row in rows {
        let Some(filters) = row.request.get_mut("filters") else {
            continue;
        };
        let filters = filters.as_array_mut().ok_or(RunnerDbError::UnknownValue)?;
        let mut changed = false;
        for value in filters {
            if value.is_null() {
                continue;
            }
            let text = value.as_str().ok_or(RunnerDbError::UnknownValue)?;
            if text
                .strip_prefix("prop:")
                .and_then(|s| s.split(':').next())
                .is_some_and(|key| keys.iter().any(|k| k == key))
            {
                *value = serde_json::Value::Null;
                changed = true;
            }
        }
        if changed {
            sqlx::query!("/*cp:runner_redact_filter*/ UPDATE public.export SET request=$1 WHERE id=$2 AND project_id=$3",row.request,row.id,project)
                .execute(&mut *tx).await.map_err(db)?;
        }
    }
    tx.commit().await.map_err(db)?;
    Ok(CpPurge::Done)
}
