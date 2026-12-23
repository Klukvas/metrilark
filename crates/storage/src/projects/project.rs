use super::audit::{self, Action};
use super::{
    PgProjects, ProjectDeletionSummary, ProjectError, ProjectInput, ProjectPatch, ProjectView,
    ReportReader, TimezoneChange, guard,
};
use crate::auth::transaction::Tx;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use metrilark_control::{
    authz::Rule, goal::validate_primary_goal_candidate, plan::PlanInterface,
    project::canonical_timezone,
};
use metrilark_identity::SessionDigest;
use uuid::Uuid;

impl PgProjects {
    pub async fn list_projects(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
    ) -> Result<Vec<ProjectView>, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        auth.step_up(rule)?;
        let rows=sqlx::query!("/*cp:projects_list*/ SELECT id,organization_id,name,timezone,timezone_next,timezone_switch_at,lifecycle_state,created_at,primary_goal_id FROM public.project WHERE organization_id=$1 AND lifecycle_state<>'deleted' ORDER BY created_at,id LIMIT 100",org).fetch_all(&mut *tx).await.map_err(ProjectError::db)?.into_iter().map(|row| ProjectRow { id: row.id, organization_id: row.organization_id, name: row.name, timezone: row.timezone, timezone_next: row.timezone_next, timezone_switch_at: row.timezone_switch_at, lifecycle_state: row.lifecycle_state, created_at: row.created_at, primary_goal_id: row.primary_goal_id }).collect::<Vec<_>>();
        let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
        let holds=sqlx::query!("/*cp:projects_list_holds*/ SELECT project_id,held_at FROM public.registry_hold WHERE kind='project' AND project_id=ANY($1) AND confirmed_at IS NULL AND voided_at IS NULL",&ids).fetch_all(&mut *tx).await.map_err(ProjectError::db)?;
        let deletions=sqlx::query!("/*cp:projects_list_deletions*/ SELECT project_id,requested_at,purge_after,cancel_pending_at FROM public.deletion_job WHERE kind='project' AND project_id=ANY($1) AND state NOT IN ('deleted','cancelled')",&ids).fetch_all(&mut *tx).await.map_err(ProjectError::db)?;
        let now = crate::auth::transaction::now(&mut tx).await?;
        let items = rows
            .into_iter()
            .map(|row| {
                let held_at = holds
                    .iter()
                    .find(|hold| hold.project_id == Some(row.id))
                    .map(|hold| hold.held_at);
                let deletion = deletions
                    .iter()
                    .find(|job| job.project_id == Some(row.id))
                    .map(|job| ProjectDeletionSummary {
                        requested_at: job.requested_at,
                        purge_after: job.purge_after,
                        cancel_pending_at: job.cancel_pending_at,
                    });
                project_view(row, held_at, deletion, now)
            })
            .collect::<Result<Vec<_>, _>>()?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(items)
    }

    pub async fn get_project<'r>(
        &self,
        reader: impl Into<ReportReader<'r>>,
        rule: &Rule,
        org: Uuid,
        id: Uuid,
    ) -> Result<ProjectView, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let result = guard::enter_report(&mut tx, reader.into(), rule, org, id).await?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(result)
    }

    pub async fn create_project(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        input: &ProjectInput,
        plan: &dyn PlanInterface,
    ) -> Result<ProjectView, ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        auth.step_up(rule)?;
        let input = input.validated()?;
        creation_limits(&mut tx, org).await?;
        let (_, local_date, _) = clock(&mut tx, &input.timezone).await?;
        let row=sqlx::query!("/*cp:projects_insert*/ INSERT INTO public.project (organization_id,name,timezone,first_analytic_date) VALUES ($1,$2,$3,$4) RETURNING id",org,input.name,input.timezone,local_date).fetch_one(&mut *tx).await.map_err(ProjectError::db)?;
        sqlx::query!("/*cp:projects_settings_insert*/ INSERT INTO public.project_settings (project_id) VALUES ($1)",row.id).execute(&mut *tx).await.map_err(ProjectError::db)?;
        super::settings::replace_domains(&mut tx, row.id, &input.domains).await?;
        for (kind, filter) in [("production", true), ("staging", false)] {
            let env=sqlx::query!("/*cp:projects_environment_insert*/ INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES ($1,$2,$3) RETURNING id",row.id,kind,filter).fetch_one(&mut *tx).await.map_err(ProjectError::db)?;
            super::environments::insert_identifier(&mut tx, env.id, kind).await?;
        }
        if !plan.is_internal() {
            // No project can have been deleted between this count and INSERT: the
            // organization lock is shared with lifecycle operations.
            let projects = sqlx::query!(
                "/*cp:projects_all_ids*/ SELECT id FROM public.project WHERE organization_id=$1",
                org
            )
            .fetch_all(&mut *tx)
            .await
            .map_err(ProjectError::db)?;
            // The organization lock above is the one the billing webhook takes
            // before it writes a plan version, so this answer holds until COMMIT.
            let has_plan = crate::billing::has_plan_version(&mut tx, org)
                .await
                .map_err(from_billing)?;
            if trial_may_start(projects.len(), has_plan) {
                sqlx::query!("/*cp:projects_trial_start*/ UPDATE public.organization SET trial_started_at=date_trunc('hour',now()) WHERE id=$1 AND trial_eligible AND trial_started_at IS NULL AND created_at>=now()-interval '30 days'",org).execute(&mut *tx).await.map_err(ProjectError::db)?;
            }
        }
        audit::record(&mut tx, org, auth.caller, Action::Created, row.id).await?;
        let result = view(&mut tx, org, row.id).await?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(result)
    }

    pub async fn update_project(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        id: Uuid,
        patch: &ProjectPatch,
    ) -> Result<ProjectView, ProjectError> {
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, org).await?;
        let before = guard::project(&mut tx, org, id).await?;
        auth.step_up(rule)?;
        patch.validate()?;
        let mut fields = Vec::new();
        if let Some(name) = &patch.name {
            if *name != before.name {
                fields.push("name");
            }
            sqlx::query!(
                "/*cp:projects_rename*/ UPDATE public.project SET name=$2 WHERE id=$1",
                id,
                name
            )
            .execute(&mut *tx)
            .await
            .map_err(ProjectError::db)?;
        }
        if let Some(timezone) = &patch.timezone {
            let timezone = canonical_timezone(timezone)?;
            if timezone != before.timezone || before.timezone_change.is_some() {
                let pause=sqlx::query!("/*cp:projects_reports_pause*/ SELECT job FROM public.maintenance_pause WHERE job IN ('reports','all')").fetch_all(&mut *tx).await.map_err(ProjectError::db)?;
                if !pause.is_empty() {
                    return Err(ProjectError::ReportsRestoring);
                }
                fields.push("timezone");
                let (_, _, midnight) = clock(&mut tx, &before.timezone).await?;
                let next = (timezone != before.timezone).then_some(timezone);
                let switch = next.map(|_| midnight);
                sqlx::query!("/*cp:projects_timezone*/ UPDATE public.project SET timezone=$2,timezone_next=$3,timezone_switch_at=$4 WHERE id=$1",id,before.timezone,next,switch).execute(&mut *tx).await.map_err(ProjectError::db)?;
            }
        }
        if let Some(primary) = &patch.primary_goal_id {
            match primary {
                None => {
                    if before.primary_goal_id.is_some() {
                        fields.push("primary_goal_id");
                    }
                    sqlx::query!(
                        "/*cp:projects_primary_goal_clear*/ UPDATE public.project SET primary_goal_id=NULL WHERE id=$1",
                        id
                    )
                    .execute(&mut *tx)
                    .await
                    .map_err(ProjectError::db)?;
                }
                Some(goal_id) => {
                    let trusted =
                        super::goals::goal_match_is_trusted_server(&mut tx, id, *goal_id).await?;
                    let same_project = trusted.is_some();
                    validate_primary_goal_candidate(same_project, trusted.unwrap_or(false))?;
                    if before.primary_goal_id != Some(*goal_id) {
                        fields.push("primary_goal_id");
                    }
                    sqlx::query!(
                        "/*cp:projects_primary_goal_set*/ UPDATE public.project SET primary_goal_id=$2 WHERE id=$1",
                        id,
                        *goal_id
                    )
                    .execute(&mut *tx)
                    .await
                    .map_err(ProjectError::db)?;
                }
            }
        }
        if !fields.is_empty() {
            audit::record(&mut tx, org, auth.caller, Action::Updated(fields), id).await?;
        }
        let result = view(&mut tx, org, id).await?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(result)
    }
}

/// The first project starts the trial (ADR-0004 п. 2а) unless the
/// organization already has a plan version: a plan paid before the first
/// project holds version 1, the trial version would collide with it, and a
/// paying organization has nothing to gain from a trial window.
fn trial_may_start(project_count: usize, has_plan_version: bool) -> bool {
    project_count == 1 && !has_plan_version
}

/// `TenancyError::db` has already logged the cause.
fn from_billing(error: crate::tenancy::TenancyError) -> ProjectError {
    match error {
        crate::tenancy::TenancyError::LockTimeout => ProjectError::LockTimeout,
        _ => ProjectError::Unavailable,
    }
}

async fn creation_limits(tx: &mut Tx<'_>, org: Uuid) -> Result<(), ProjectError> {
    let rows=sqlx::query!("/*cp:projects_limits*/ SELECT lifecycle_state,created_at FROM public.project WHERE organization_id=$1 ORDER BY created_at",org).fetch_all(&mut **tx).await.map_err(ProjectError::db)?;
    if rows
        .iter()
        .filter(|r| r.lifecycle_state != "deleted")
        .count()
        >= 100
    {
        return Err(ProjectError::LimitExceeded);
    }
    let now = crate::auth::transaction::now(tx).await?;
    let recent: Vec<_> = rows
        .iter()
        .filter(|r| r.created_at > now - Duration::days(31))
        .collect();
    if recent.len() >= 100 {
        let frees = recent[recent.len() - 100].created_at + Duration::days(31);
        return Err(ProjectError::RateLimited {
            retry_after: (frees - now).num_seconds().clamp(1, 86_400) as u64,
            scope: "organization",
        });
    }
    Ok(())
}

struct ProjectRow {
    id: Uuid,
    organization_id: Uuid,
    name: Option<String>,
    timezone: Option<String>,
    timezone_next: Option<String>,
    timezone_switch_at: Option<DateTime<Utc>>,
    lifecycle_state: String,
    created_at: DateTime<Utc>,
    primary_goal_id: Option<Uuid>,
}

pub(super) async fn view(
    tx: &mut Tx<'_>,
    org: Uuid,
    id: Uuid,
) -> Result<ProjectView, ProjectError> {
    view_mode(tx, org, id, true).await
}

pub(super) async fn view_read(
    tx: &mut Tx<'_>,
    org: Uuid,
    id: Uuid,
) -> Result<ProjectView, ProjectError> {
    view_mode(tx, org, id, false).await
}

async fn view_mode(
    tx: &mut Tx<'_>,
    org: Uuid,
    id: Uuid,
    lock: bool,
) -> Result<ProjectView, ProjectError> {
    let row = if lock {
        sqlx::query!("/*cp:projects_view_lock*/ SELECT id,organization_id,name,timezone,timezone_next,timezone_switch_at,lifecycle_state,created_at,primary_goal_id FROM public.project WHERE id=$1 AND organization_id=$2 AND lifecycle_state<>'deleted' FOR UPDATE",id,org).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.map(|row| ProjectRow { id: row.id, organization_id: row.organization_id, name: row.name, timezone: row.timezone, timezone_next: row.timezone_next, timezone_switch_at: row.timezone_switch_at, lifecycle_state: row.lifecycle_state, created_at: row.created_at, primary_goal_id: row.primary_goal_id })
    } else {
        sqlx::query!("/*cp:projects_view_read*/ SELECT id,organization_id,name,timezone,timezone_next,timezone_switch_at,lifecycle_state,created_at,primary_goal_id FROM public.project WHERE id=$1 AND organization_id=$2 AND lifecycle_state<>'deleted'",id,org).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.map(|row| ProjectRow { id: row.id, organization_id: row.organization_id, name: row.name, timezone: row.timezone, timezone_next: row.timezone_next, timezone_switch_at: row.timezone_switch_at, lifecycle_state: row.lifecycle_state, created_at: row.created_at, primary_goal_id: row.primary_goal_id })
    }.ok_or(ProjectError::NotFound)?;
    let held_at=sqlx::query!("/*cp:projects_hold*/ SELECT held_at FROM public.registry_hold WHERE kind='project' AND project_id=$1 AND confirmed_at IS NULL AND voided_at IS NULL",id).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.map(|r|r.held_at);
    let deletion = if row.lifecycle_state == "active" {
        None
    } else {
        sqlx::query!("/*cp:projects_deletion_summary*/ SELECT requested_at,purge_after,cancel_pending_at FROM public.deletion_job WHERE kind='project' AND project_id=$1 AND state NOT IN ('deleted','cancelled')",id).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.map(|r|ProjectDeletionSummary{requested_at:r.requested_at,purge_after:r.purge_after,cancel_pending_at:r.cancel_pending_at})
    };
    let now = crate::auth::transaction::now(tx).await?;
    project_view(row, held_at, deletion, now)
}

fn project_view(
    row: ProjectRow,
    held_at: Option<DateTime<Utc>>,
    deletion: Option<ProjectDeletionSummary>,
    now: DateTime<Utc>,
) -> Result<ProjectView, ProjectError> {
    let timezone = row.timezone.ok_or(ProjectError::Unavailable)?;
    let (timezone, timezone_change) = match (row.timezone_next, row.timezone_switch_at) {
        (Some(next), Some(at)) if at <= now => (next, None),
        (Some(next), Some(at)) => (
            timezone,
            Some(TimezoneChange {
                timezone: next,
                effective_at: at,
            }),
        ),
        (None, None) => (timezone, None),
        _ => return Err(ProjectError::Unavailable),
    };
    Ok(ProjectView {
        id: row.id,
        organization_id: row.organization_id,
        name: row.name.ok_or(ProjectError::Unavailable)?,
        timezone,
        primary_goal_id: row.primary_goal_id,
        timezone_change,
        lifecycle_state: row.lifecycle_state,
        deletion,
        held_at,
        created_at: row.created_at,
    })
}

async fn clock(
    tx: &mut Tx<'_>,
    timezone: &str,
) -> Result<(DateTime<Utc>, NaiveDate, DateTime<Utc>), ProjectError> {
    let row=sqlx::query!("/*cp:projects_clock*/ SELECT now() AS server_now, (now() AT TIME ZONE $1)::date AS local_date, (((now() AT TIME ZONE $1)::date + 1)::timestamp AT TIME ZONE $1) AS next_midnight",timezone).fetch_one(&mut **tx).await.map_err(ProjectError::db)?;
    Ok((
        row.server_now.ok_or(ProjectError::Unavailable)?,
        row.local_date.ok_or(ProjectError::Unavailable)?,
        row.next_midnight.ok_or(ProjectError::Unavailable)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_first_project_without_a_plan_version_starts_the_trial() {
        assert!(trial_may_start(1, false));
        assert!(!trial_may_start(1, true), "paid before the first project");
        assert!(!trial_may_start(2, false));
        assert!(!trial_may_start(2, true));
    }

    #[test]
    fn a_billing_lock_timeout_stays_a_lock_timeout() {
        use crate::tenancy::TenancyError;
        assert!(matches!(
            from_billing(TenancyError::LockTimeout),
            ProjectError::LockTimeout
        ));
        assert!(matches!(
            from_billing(TenancyError::Unavailable),
            ProjectError::Unavailable
        ));
    }
}
