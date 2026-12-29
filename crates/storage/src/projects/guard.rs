//! Membership → organization → role → object → project state. Owner locks precede
//! organization locks, matching tenancy and account deletion (ADR-0003 §16).
use super::{ProjectError, ProjectView, ReportReader};
use crate::auth::transaction::{self, Tx};
use crate::tenancy::ReadToken;
use metrilark_control::authz::{Denial, Facts, OrgState, Role, Rule};
use metrilark_identity::SessionDigest;
use uuid::Uuid;

pub(crate) struct Guard {
    pub caller: Uuid,
    reauth_fresh: bool,
}
impl Guard {
    pub fn step_up(&self, rule: &Rule) -> Result<(), ProjectError> {
        if rule.needs_step_up(None, None) && !self.reauth_fresh {
            return Err(ProjectError::ReauthenticationRequired);
        }
        Ok(())
    }
}

pub(crate) async fn enter(
    tx: &mut Tx<'_>,
    digest: &SessionDigest,
    rule: &Rule,
    organization: Uuid,
) -> Result<Guard, ProjectError> {
    enter_mode(tx, digest, rule, organization, true).await
}

// Every GET starts one snapshot before reading authorization or any resource.
// Transaction control goes through SQLx's transaction API, not the query catalog.
pub(crate) async fn begin_read(pool: &sqlx::PgPool) -> Result<Tx<'static>, ProjectError> {
    pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(ProjectError::db)
}

pub(crate) async fn enter_read(
    tx: &mut Tx<'_>,
    digest: &SessionDigest,
    rule: &Rule,
    organization: Uuid,
) -> Result<Guard, ProjectError> {
    enter_mode(tx, digest, rule, organization, false).await
}

async fn enter_mode(
    tx: &mut Tx<'_>,
    digest: &SessionDigest,
    rule: &Rule,
    organization: Uuid,
    lock: bool,
) -> Result<Guard, ProjectError> {
    let session = sqlx::query!("/*cp:projects_session*/ SELECT user_id,reauth_at,now() AS server_now FROM public.auth_session WHERE id_hash=$1 AND revoked_at IS NULL AND idle_expires_at>now() AND absolute_expires_at>now()",digest.as_bytes().as_slice()).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.ok_or(ProjectError::Unauthorized)?;
    admit_user(tx, rule, organization, session.user_id, lock, Role::Owner).await?;
    let now = session.server_now.ok_or(ProjectError::Unavailable)?;
    Ok(Guard {
        caller: session.user_id,
        reauth_fresh: session.reauth_at + chrono::Duration::minutes(10) > now,
    })
}

/// Everything [`enter_read`] checks after the session, for a known user: an
/// export job repeats its creator's admission without a session, under the
/// same rule as the request that queued it.
pub(crate) async fn admit_member(
    tx: &mut Tx<'_>,
    rule: &Rule,
    organization: Uuid,
    user_id: Uuid,
) -> Result<(), ProjectError> {
    admit_user(tx, rule, organization, user_id, false, Role::Owner).await
}

/// The token as this snapshot sees it, then its user's admission as a viewer
/// at most. A token has no re-authentication, so a rule that wants one refuses it.
async fn enter_token(
    tx: &mut Tx<'_>,
    token: &ReadToken,
    rule: &Rule,
    organization: Uuid,
) -> Result<(), ProjectError> {
    if token.organization != organization {
        return Err(Denial::NotMember.into());
    }
    sqlx::query!("/*cp:projects_read_token*/ SELECT id FROM public.api_read_token WHERE id=$1 AND revoked_at IS NULL AND expires_at>now()",token.id).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.ok_or(ProjectError::Unauthorized)?;
    admit_user(tx, rule, organization, token.user, false, Role::Viewer).await?;
    if rule.needs_step_up(None, None) {
        return Err(ProjectError::ReauthenticationRequired);
    }
    Ok(())
}

/// `ceiling` caps what the membership grants: a read token acts as a viewer
/// even for an owner.
async fn admit_user(
    tx: &mut Tx<'_>,
    rule: &Rule,
    organization: Uuid,
    user_id: Uuid,
    lock: bool,
    ceiling: Role,
) -> Result<(), ProjectError> {
    let user = sqlx::query!(
        "/*cp:projects_user*/ SELECT state FROM public.user WHERE id=$1",
        user_id
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    if user.is_none_or(|u| u.state != "active") || transaction::held(tx, user_id).await? {
        return Err(ProjectError::Unauthorized);
    }
    if role(tx, organization, user_id).await?.is_none() {
        return Err(Denial::NotMember.into());
    }
    let lifecycle = if lock {
        sqlx::query!("/*cp:projects_owners_lock*/ SELECT user_id FROM public.membership WHERE organization_id=$1 AND role='owner' ORDER BY user_id FOR UPDATE",organization).fetch_all(&mut **tx).await.map_err(ProjectError::db)?;
        sqlx::query!("/*cp:projects_org_lock*/ SELECT lifecycle_state FROM public.organization WHERE id=$1 FOR UPDATE",organization).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.map(|row| row.lifecycle_state)
    } else {
        sqlx::query!(
            "/*cp:projects_org_read*/ SELECT lifecycle_state FROM public.organization WHERE id=$1",
            organization
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(ProjectError::db)?
        .map(|row| row.lifecycle_state)
    };
    let held = sqlx::query!("/*cp:projects_org_hold*/ SELECT held_at FROM public.registry_hold WHERE kind='organization' AND organization_id=$1 AND confirmed_at IS NULL AND voided_at IS NULL",organization).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?.is_some();
    let state = lifecycle.map_or(OrgState::Gone, |lifecycle| {
        OrgState::from_lifecycle(&lifecycle, held)
    });
    rule.admit(Facts {
        role: role(tx, organization, user_id)
            .await?
            .map(|role| role.min(ceiling)),
        state,
        acting_on_self: false,
    })?;
    Ok(())
}

async fn role(tx: &mut Tx<'_>, org: Uuid, user: Uuid) -> Result<Option<Role>, ProjectError> {
    let row = sqlx::query!("/*cp:projects_member*/ SELECT role FROM public.membership WHERE organization_id=$1 AND user_id=$2",org,user).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?;
    row.map(|r| Role::parse(&r.role).ok_or(ProjectError::Unavailable))
        .transpose()
}

/// The admission of a read over a whole organization (`listProjects`, the
/// portfolio). An export job covers one project and never reads these.
pub(crate) async fn enter_organization(
    tx: &mut Tx<'_>,
    reader: ReportReader<'_>,
    rule: &Rule,
    organization: Uuid,
) -> Result<(), ProjectError> {
    match reader {
        ReportReader::Session(digest) => enter_read(tx, digest, rule, organization)
            .await?
            .step_up(rule),
        ReportReader::Token(token) => enter_token(tx, token, rule, organization).await,
        ReportReader::Export(_) => Err(ProjectError::NotFound),
    }
}

/// The admission of one report read: the session's, the token's, or the export
/// job's requester under the same rule; then the project, active and not held.
/// A job has no fresh re-authentication, so a rule that wants one refuses it.
pub(crate) async fn enter_report(
    tx: &mut Tx<'_>,
    reader: ReportReader<'_>,
    rule: &Rule,
    organization: Uuid,
    project: Uuid,
) -> Result<ProjectView, ProjectError> {
    match reader {
        ReportReader::Session(digest) => {
            let auth = enter_read(tx, digest, rule, organization).await?;
            let view = project_read(tx, organization, project).await?;
            auth.step_up(rule)?;
            Ok(view)
        }
        ReportReader::Token(token) => {
            enter_token(tx, token, rule, organization).await?;
            project_read(tx, organization, project).await
        }
        ReportReader::Export(job) => {
            if !job.covers(organization, project) {
                return Err(ProjectError::NotFound);
            }
            admit_member(tx, rule, organization, job.requester).await?;
            let view = project_read(tx, organization, project).await?;
            if rule.needs_step_up(None, None) {
                return Err(ProjectError::ReauthenticationRequired);
            }
            Ok(view)
        }
    }
}

pub(crate) async fn project(
    tx: &mut Tx<'_>,
    org: Uuid,
    id: Uuid,
) -> Result<ProjectView, ProjectError> {
    let view = super::project::view(tx, org, id).await?;
    if view.lifecycle_state != "active" || view.held_at.is_some() {
        return Err(ProjectError::ProjectDeleting);
    }
    Ok(view)
}

pub(crate) async fn project_read(
    tx: &mut Tx<'_>,
    org: Uuid,
    id: Uuid,
) -> Result<ProjectView, ProjectError> {
    let view = super::project::view_read(tx, org, id).await?;
    if view.lifecycle_state != "active" || view.held_at.is_some() {
        return Err(ProjectError::ProjectDeleting);
    }
    Ok(view)
}
