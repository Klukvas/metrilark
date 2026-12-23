//! What the runner reads each cycle (4-06 S14, ADR-0007 п. 13): the pause,
//! the open jobs, the unconfirmed holds, and the attempts of a failing step.
use super::RunnerDbError;
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// Five failed attempts page the operator (data model: `attempts` ≤ 5 per
/// 24 h); the runner spaces them out, then tries once a day counted from
/// `last_failed_at` (S14 decision, amended 2026-12-20 and in stage 5).
pub const MAX_ATTEMPTS: i32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Project,
    Organization,
    PropertyKeys,
}

impl JobKind {
    /// `deletion_job.kind`.
    pub fn as_str(self) -> &'static str {
        match self {
            JobKind::Project => "project",
            JobKind::Organization => "organization",
            JobKind::PropertyKeys => "property_keys",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Scheduled,
    Fenced,
    Purging,
    Verifying,
}

/// A deletion job not yet `deleted` or `cancelled`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenJob {
    pub id: Uuid,
    pub kind: JobKind,
    pub organization_id: Uuid,
    pub project_id: Option<Uuid>,
    pub property_keys: Vec<String>,
    pub state: JobState,
    pub lifecycle_seq: i64,
    pub cancel_pending: bool,
    pub purge_after: DateTime<Utc>,
    pub fence_acked_at: Option<DateTime<Utc>>,
    pub attempts: i32,
}

/// An unconfirmed registry hold (ADR-0007 п. 4): jobs it covers are skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    pub kind: String,
    pub organization_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
    pub key_name: Option<String>,
}

/// `deletion_runner` or `all` in `maintenance_pause` stops the whole cycle.
pub async fn paused(pool: &sqlx::PgPool) -> Result<bool, RunnerDbError> {
    let rows = sqlx::query!("/*cp:runner_paused*/ SELECT job FROM public.maintenance_pause WHERE job IN ('all','deletion_runner')").fetch_all(pool).await.map_err(RunnerDbError::Database)?;
    Ok(!rows.is_empty())
}

/// Open jobs, oldest request first.
pub async fn open_jobs(pool: &sqlx::PgPool) -> Result<Vec<OpenJob>, RunnerDbError> {
    let rows = sqlx::query!("/*cp:runner_open_jobs*/ SELECT id,kind,organization_id,project_id,property_keys,state,lifecycle_seq,cancel_pending_at,purge_after,fence_acked_at,attempts FROM public.deletion_job WHERE state IN ('deleting.scheduled','deleting.fenced','deleting.purging','deleting.verifying') ORDER BY requested_at,id").fetch_all(pool).await.map_err(RunnerDbError::Database)?;
    rows.into_iter()
        .map(|row| {
            Ok(OpenJob {
                id: row.id,
                kind: kind(&row.kind)?,
                organization_id: row.organization_id,
                project_id: row.project_id,
                property_keys: row.property_keys.unwrap_or_default(),
                state: state(&row.state)?,
                lifecycle_seq: row.lifecycle_seq,
                cancel_pending: row.cancel_pending_at.is_some(),
                purge_after: row.purge_after,
                fence_acked_at: row.fence_acked_at,
                attempts: row.attempts,
            })
        })
        .collect()
}

pub async fn holds(pool: &sqlx::PgPool) -> Result<Vec<Hold>, RunnerDbError> {
    let rows = sqlx::query!("/*cp:runner_holds*/ SELECT kind,organization_id,project_id,key_name FROM public.registry_hold WHERE confirmed_at IS NULL AND voided_at IS NULL").fetch_all(pool).await.map_err(RunnerDbError::Database)?;
    Ok(rows
        .into_iter()
        .map(|row| Hold {
            kind: row.kind,
            organization_id: row.organization_id,
            project_id: row.project_id,
            key_name: row.key_name,
        })
        .collect())
}

/// Whether a hold covers the job. Conservative: skipping destroys nothing.
/// An organization job stops on a hold of any of its projects (as its fence
/// does); a key job only on a hold of its project, organization or keys.
pub fn held(job: &OpenJob, holds: &[Hold]) -> bool {
    holds.iter().any(|hold| {
        if hold.organization_id != Some(job.organization_id) {
            return false;
        }
        match hold.kind.as_str() {
            "organization" => true,
            "project" => job.kind == JobKind::Organization || hold.project_id == job.project_id,
            "property_key" => match job.kind {
                JobKind::Organization => true,
                JobKind::Project => hold.project_id == job.project_id,
                JobKind::PropertyKeys => {
                    hold.project_id == job.project_id
                        && hold
                            .key_name
                            .as_ref()
                            .is_some_and(|key| job.property_keys.contains(key))
                }
            },
            _ => false,
        }
    })
}

/// A failed step: one more attempt, its stable code and the moment it failed
/// on the runner's clock. The moment outlives a worker restart, so a job out
/// of attempts keeps its one try a day (stage 5, P2).
pub async fn record_failure(
    pool: &sqlx::PgPool,
    job: Uuid,
    code: &str,
    at: DateTime<Utc>,
) -> Result<(), RunnerDbError> {
    sqlx::query!("/*cp:runner_job_failed*/ UPDATE public.deletion_job SET attempts=attempts+1,last_error=$2,last_failed_at=$3 WHERE id=$1",job,code,at).execute(pool).await.map_err(RunnerDbError::Database)?;
    Ok(())
}

/// The job moved on: its failures no longer count.
pub async fn clear_failures(pool: &sqlx::PgPool, job: Uuid) -> Result<(), RunnerDbError> {
    sqlx::query!("/*cp:runner_job_recovered*/ UPDATE public.deletion_job SET attempts=0,last_error=NULL,last_failed_at=NULL WHERE id=$1 AND (attempts<>0 OR last_error IS NOT NULL OR last_failed_at IS NOT NULL)",job).execute(pool).await.map_err(RunnerDbError::Database)?;
    Ok(())
}

/// When the job last failed; `None` also for a row failed before the column
/// existed. Read only for a job out of attempts, which pages anyway.
pub async fn last_failed_at(
    pool: &sqlx::PgPool,
    job: Uuid,
) -> Result<Option<DateTime<Utc>>, RunnerDbError> {
    let row = sqlx::query!(
        "/*cp:runner_job_last_failure*/ SELECT last_failed_at FROM public.deletion_job WHERE id=$1",
        job
    )
    .fetch_optional(pool)
    .await
    .map_err(RunnerDbError::Database)?;
    Ok(row.and_then(|row| row.last_failed_at))
}

fn kind(text: &str) -> Result<JobKind, RunnerDbError> {
    match text {
        "project" => Ok(JobKind::Project),
        "organization" => Ok(JobKind::Organization),
        "property_keys" => Ok(JobKind::PropertyKeys),
        _ => Err(RunnerDbError::UnknownValue),
    }
}

fn state(text: &str) -> Result<JobState, RunnerDbError> {
    match text {
        "deleting.scheduled" => Ok(JobState::Scheduled),
        "deleting.fenced" => Ok(JobState::Fenced),
        "deleting.purging" => Ok(JobState::Purging),
        "deleting.verifying" => Ok(JobState::Verifying),
        _ => Err(RunnerDbError::UnknownValue),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(kind: JobKind, project: Option<Uuid>, keys: &[&str]) -> OpenJob {
        OpenJob {
            id: Uuid::new_v4(),
            kind,
            organization_id: Uuid::from_u128(1),
            project_id: project,
            property_keys: keys.iter().map(|key| (*key).to_owned()).collect(),
            state: JobState::Scheduled,
            lifecycle_seq: 1,
            cancel_pending: false,
            purge_after: DateTime::UNIX_EPOCH,
            fence_acked_at: None,
            attempts: 0,
        }
    }

    fn hold(kind: &str, project: Option<u128>, key: Option<&str>) -> Hold {
        Hold {
            kind: kind.to_owned(),
            organization_id: Some(Uuid::from_u128(1)),
            project_id: project.map(Uuid::from_u128),
            key_name: key.map(str::to_owned),
        }
    }

    #[test]
    fn holds_cover_their_entity_and_nothing_else() {
        let site = Some(Uuid::from_u128(2));
        let project = job(JobKind::Project, site, &[]);
        let keys = job(JobKind::PropertyKeys, site, &["email"]);
        let organization = job(JobKind::Organization, None, &[]);
        assert!(held(&project, &[hold("organization", None, None)]));
        assert!(held(&project, &[hold("project", Some(2), None)]));
        assert!(!held(&project, &[hold("project", Some(3), None)]));
        assert!(held(&organization, &[hold("project", Some(3), None)]));
        assert!(held(&keys, &[hold("property_key", Some(2), Some("email"))]));
        assert!(!held(&keys, &[hold("property_key", Some(2), Some("plan"))]));
        let mut foreign = hold("organization", None, None);
        foreign.organization_id = Some(Uuid::from_u128(9));
        assert!(!held(&project, &[foreign]));
        let user = Hold {
            kind: "user".to_owned(),
            organization_id: None,
            project_id: None,
            key_name: None,
        };
        assert!(!held(&organization, &[user]));
    }
}
