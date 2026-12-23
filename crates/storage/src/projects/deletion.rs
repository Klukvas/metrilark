//! Project and property deletion resources. The lifecycle functions own every
//! state transition; the API stops at the fence (the purge belongs to 4-06).
use super::{PgProjects, ProjectError, guard};
use crate::auth::transaction::Tx;
use crate::tenancy::{AuditActor, DeletionView, Requested};
use chrono::{DateTime, Duration, Utc};
use metrilark_control::authz::Rule;
use metrilark_identity::SessionDigest;
use sqlx::Error;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct ProjectDeletionView {
    pub project: Uuid,
    pub deletion: DeletionView,
}

#[derive(Debug, Clone)]
pub struct PropertyDeletionView {
    pub id: Uuid,
    pub project: Uuid,
    pub keys: Vec<String>,
    pub state: &'static str,
    pub requested_at: DateTime<Utc>,
    pub requested_by: AuditActor,
    pub completed_at: Option<DateTime<Utc>>,
    pub purged_at: Option<DateTime<Utc>>,
}
impl PropertyDeletionView {
    pub fn live_purge_deadline(&self) -> DateTime<Utc> {
        self.requested_at + Duration::hours(48)
    }
    pub fn backups_expire_by(&self) -> Option<DateTime<Utc>> {
        self.purged_at.map(|at| at + Duration::days(35))
    }
}

impl PgProjects {
    pub async fn project_deletion(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
    ) -> Result<ProjectDeletionView, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        super::project::view_read(&mut tx, org, project).await?;
        let view = current(&mut tx, org, project)
            .await?
            .ok_or(ProjectError::NotFound)?;
        auth.step_up(rule)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(view)
    }

    pub async fn request_project_deletion(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
    ) -> Result<(ProjectDeletionView, Requested), ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        timeout(&mut tx).await?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        let target = super::project::view(&mut tx, org, project).await?;
        auth.step_up(rule)?;
        if let Some(view) = current(&mut tx, org, project).await? {
            return Ok((view, Requested::Existing));
        }
        if target.lifecycle_state != "active" || target.held_at.is_some() {
            return Err(ProjectError::InvalidLifecycleState);
        }
        project_limit(&mut tx, org).await?;
        sqlx::query!("/*cp:projects_deletion_schedule*/ SELECT deletion_job_id,lifecycle_seq,purge_after FROM public.lifecycle_schedule('project',$1,$2)",project,auth.caller).fetch_one(&mut *tx).await.map_err(lifecycle_error)?;
        self.deletion_letters(&mut tx, org, project, false).await?;
        let view = current(&mut tx, org, project)
            .await?
            .ok_or(ProjectError::Unavailable)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok((view, Requested::Created))
    }

    pub async fn request_property_deletion(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        keys: &[String],
    ) -> Result<PropertyDeletionView, ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        timeout(&mut tx).await?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        guard::project(&mut tx, org, project).await?;
        validate_keys(keys)?;
        auth.step_up(rule)?;
        let job = sqlx::query!("/*cp:projects_property_delete*/ SELECT deletion_job_id,registry_seq FROM public.property_keys_delete_request($1,$2,$3)",project,keys,auth.caller).fetch_one(&mut *tx).await.map_err(lifecycle_error)?.deletion_job_id.ok_or(ProjectError::Unavailable)?;
        let view = property(&mut tx, project, job).await?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(view)
    }

    pub async fn property_deletion(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        job: Uuid,
    ) -> Result<PropertyDeletionView, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        // This precedes looking up the job, including internally cancelled jobs.
        guard::project_read(&mut tx, org, project).await?;
        let view = property(&mut tx, project, job).await?;
        auth.step_up(rule)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(view)
    }
}

pub(super) async fn timeout(tx: &mut Tx<'_>) -> Result<(), ProjectError> {
    sqlx::query!("/*cp:projects_deletion_lock_timeout*/ SET LOCAL lock_timeout = '1s'")
        .execute(&mut **tx)
        .await
        .map_err(lifecycle_error)?;
    Ok(())
}

async fn project_limit(tx: &mut Tx<'_>, org: Uuid) -> Result<(), ProjectError> {
    let recent = sqlx::query!("/*cp:projects_deletion_limit*/ SELECT requested_at FROM public.deletion_job WHERE organization_id=$1 AND kind='project' AND requested_at>now()-interval '1 day' ORDER BY requested_at",org).fetch_all(&mut **tx).await.map_err(ProjectError::db)?;
    if recent.len() >= 5 {
        let now = crate::auth::transaction::now(tx).await?;
        return Err(ProjectError::DeletionRateLimited {
            retry_after: (recent[recent.len() - 5].requested_at + Duration::days(1) - now)
                .num_seconds()
                .clamp(1, 86_400) as u64,
        });
    }
    Ok(())
}

pub(super) async fn current(
    tx: &mut Tx<'_>,
    org: Uuid,
    project: Uuid,
) -> Result<Option<ProjectDeletionView>, ProjectError> {
    let row = sqlx::query!("/*cp:projects_deletion_current*/ SELECT id,state,requested_at,requested_by,purge_after,cancel_pending_at,fenced_at,purged_at,completed_at FROM public.deletion_job WHERE kind='project' AND project_id=$1 AND state NOT IN ('deleted','cancelled')",project).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?;
    let Some(row) = row else { return Ok(None) };
    let requested_by = match row.requested_by {
        Some(id) => Some(actor(tx, id).await?),
        None => None,
    };
    Ok(Some(ProjectDeletionView {
        project,
        deletion: DeletionView {
            job: row.id,
            organization: org,
            state: row.state,
            requested_at: row.requested_at,
            requested_by,
            purge_after: row.purge_after,
            cancel_pending_at: row.cancel_pending_at,
            fenced_at: row.fenced_at,
            purged_at: row.purged_at,
            completed_at: row.completed_at,
        },
    }))
}

async fn actor(tx: &mut Tx<'_>, id: Uuid) -> Result<AuditActor, ProjectError> {
    let row = sqlx::query!(
        "/*cp:projects_deletion_actor*/ SELECT name,state,email FROM public.user WHERE id=$1",
        id
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    let held = crate::auth::transaction::held(tx, id).await?;
    let deleted = held
        || row
            .as_ref()
            .is_none_or(|r| r.state != "active" || r.email.is_none());
    Ok(AuditActor {
        user_id: id,
        name: row.filter(|_| !deleted).and_then(|r| r.name),
        deleted,
    })
}

async fn property(
    tx: &mut Tx<'_>,
    project: Uuid,
    job: Uuid,
) -> Result<PropertyDeletionView, ProjectError> {
    let row = sqlx::query!("/*cp:projects_property_deletion*/ SELECT id,property_keys,state,requested_at,requested_by,purged_at,completed_at FROM public.deletion_job WHERE kind='property_keys' AND project_id=$1 AND id=$2",project,job).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.ok_or(ProjectError::NotFound)?;
    let state = match row.state.as_str() {
        "deleting.fenced" => "hidden",
        "deleting.purging" => "purging",
        "deleting.verifying" => "verifying",
        "deleted" => "completed",
        // A parent fence cancels this job. Parent visibility checks run first.
        _ => return Err(ProjectError::NotFound),
    };
    Ok(PropertyDeletionView {
        id: row.id,
        project,
        keys: row.property_keys.ok_or(ProjectError::Unavailable)?,
        state,
        requested_at: row.requested_at,
        requested_by: actor(tx, row.requested_by.ok_or(ProjectError::Unavailable)?).await?,
        completed_at: row.completed_at,
        purged_at: row.purged_at,
    })
}

pub fn validate_keys(keys: &[String]) -> Result<(), ProjectError> {
    let valid = (1..=20).contains(&keys.len())
        && keys.iter().all(|key| {
            key.len() <= 64
                && key.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && key
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
        && keys
            .iter()
            .enumerate()
            .all(|(i, key)| !keys[..i].contains(key));
    if valid {
        Ok(())
    } else {
        Err(ProjectError::Validation {
            path: "/keys".into(),
            code: "invalid",
        })
    }
}

pub(super) fn lifecycle_error(error: Error) -> ProjectError {
    if let Error::Database(ref db) = error {
        match db.code().as_deref() {
            Some("MLK01") => return ProjectError::InvalidLifecycleState,
            Some("MLK02") => return ProjectError::DeletionNotCancellable,
            Some("MLK04") => {
                return ProjectError::DeletionRateLimited {
                    retry_after: db
                        .message()
                        .parse::<u64>()
                        .unwrap_or(86_400)
                        .clamp(1, 86_400),
                };
            }
            Some("55P03") => return ProjectError::LockTimeout,
            _ => {}
        }
    }
    ProjectError::db(error)
}
