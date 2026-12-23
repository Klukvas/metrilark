//! Invitations by owners: list, create, revoke and resend (ADR-0003 п. 8, 9).
//! The letter is an outbox row; its token is made by the worker at send time,
//! never here, so no open token reaches the database (mail/invitation.rs).
use super::audit::{self, Action};
use super::guard::{commit, enter};
use super::invitation_budget::{self as budget};
use super::invitation_close::{expire_due, retire};
use super::members::{Person, people};
use super::{PgTenancy, TenancyError, stored_role};
use crate::auth::transaction::{self, Tx};
use chrono::{DateTime, Utc};
use metrilark_control::authz::{Role, Rule};
use metrilark_control::invitation::InvitationState;
use metrilark_control::plan::PlanInterface;
use metrilark_identity::{EmailForms, SessionDigest, SessionKeys};
use uuid::Uuid;

/// Who invited, as the API may show it: a tombstone has no name.
#[derive(Debug, Clone)]
pub struct Inviter {
    pub user_id: Uuid,
    pub name: Option<String>,
    pub deleted: bool,
}
/// OpenAPI `Invitation`. `email` is null once a closed invitation's address
/// was cleared (30 days after closing, ADR-0003 п. 14).
#[derive(Clone)]
pub struct InvitationView {
    pub id: Uuid,
    pub email: Option<String>,
    pub role: Role,
    pub state: InvitationState,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub invited_by: Inviter,
    pub delivery: String,
}
impl std::fmt::Debug for InvitationView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InvitationView")
            .field("id", &self.id)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}
/// OpenAPI `InvitationLookup`: shown only to the holder of a live token.
#[derive(Clone)]
pub struct InvitationLookup {
    pub organization_name: String,
    pub role: Role,
    pub email: EmailForms,
    pub expires_at: DateTime<Utc>,
    pub account_exists: bool,
}
impl std::fmt::Debug for InvitationLookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InvitationLookup")
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

/// `InvitationList.maxItems`: pending invitations precede the newest closed ones.
const LIST_LIMIT: i64 = 500;

struct Row {
    id: Uuid,
    email: Option<String>,
    role: String,
    state: String,
    invited_by: Uuid,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    delivery: String,
}

async fn views(tx: &mut Tx<'_>, rows: Vec<Row>) -> Result<Vec<InvitationView>, TenancyError> {
    let now = transaction::now(tx).await?;
    let inviters: Vec<Uuid> = rows.iter().map(|r| r.invited_by).collect();
    let people = people(tx, &inviters).await?;
    rows.into_iter()
        .map(|row| {
            let inviter = people.get(&row.invited_by);
            view(row, now, inviter)
        })
        .collect()
}
fn view(
    row: Row,
    now: DateTime<Utc>,
    inviter: Option<&Person>,
) -> Result<InvitationView, TenancyError> {
    let state = InvitationState::parse(&row.state)
        .ok_or_else(|| TenancyError::from(crate::auth::AuthError::stored()))?;
    Ok(InvitationView {
        id: row.id,
        email: row.email,
        role: stored_role(&row.role)?,
        state: state.effective(row.expires_at, now),
        created_at: row.created_at,
        expires_at: row.expires_at,
        invited_by: Inviter {
            user_id: row.invited_by,
            name: inviter.and_then(|p| p.name.clone()),
            deleted: inviter.is_none_or(|p| p.tombstone),
        },
        delivery: row.delivery,
    })
}

async fn one(
    tx: &mut Tx<'_>,
    organization: Uuid,
    id: Uuid,
) -> Result<InvitationView, TenancyError> {
    let r=sqlx::query!("/*cp:tenancy_invitation_view*/ SELECT id,email,role,state,invited_by,created_at,expires_at,delivery FROM public.invitation WHERE id=$1 AND organization_id=$2",id,organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.ok_or(TenancyError::NotFound)?;
    let row = Row {
        id: r.id,
        email: r.email,
        role: r.role,
        state: r.state,
        invited_by: r.invited_by,
        created_at: r.created_at,
        expires_at: r.expires_at,
        delivery: r.delivery,
    };
    let mut list = views(tx, vec![row]).await?;
    list.pop().ok_or(TenancyError::NotFound)
}

/// The invitation of this organization, locked; 404 for another organization's id.
async fn lock(
    tx: &mut Tx<'_>,
    organization: Uuid,
    id: Uuid,
) -> Result<InvitationState, TenancyError> {
    let row=sqlx::query!("/*cp:tenancy_invitation_lock*/ SELECT state FROM public.invitation WHERE id=$1 AND organization_id=$2 FOR UPDATE",id,organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.ok_or(TenancyError::NotFound)?;
    InvitationState::parse(&row.state).ok_or_else(|| crate::auth::AuthError::stored().into())
}

/// One letter in the outbox; the address is read from the invitation at send time.
async fn queue_letter(
    tx: &mut Tx<'_>,
    keys: &SessionKeys,
    invitation: Uuid,
    organization: Uuid,
    email: &EmailForms,
) -> Result<(), TenancyError> {
    let mac = keys.limit_mac(email.limit());
    sqlx::query!("/*cp:tenancy_invitation_letter*/ INSERT INTO public.notification_outbox (kind,invitation_id,organization_id,recipient_limit_hmac) VALUES ('invitation',$1,$2,$3)",invitation,organization,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(())
}

/// The organization's daily letter budget from the plan interface.
async fn letters_per_day(
    tx: &mut Tx<'_>,
    organization: Uuid,
    plan: &dyn PlanInterface,
) -> Result<u32, TenancyError> {
    let row = sqlx::query!(
        "/*cp:tenancy_org_trial*/ SELECT trial_eligible FROM public.organization WHERE id=$1",
        organization
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(TenancyError::db)?;
    let (billing, _) = super::orgs::billing_state(tx, organization).await?;
    let standing = plan.standing_in(row.trial_eligible, &billing.billing_state);
    Ok(plan.invitations_per_day(standing))
}

impl PgTenancy {
    /// Caller already admitted as owner. Live ones and those closed in the last
    /// 30 days; pending first, then most recently closed.
    pub async fn invitations(
        &self,
        organization: Uuid,
    ) -> Result<Vec<InvitationView>, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        // Pending first so the cut only ever drops the oldest closed ones; the
        // organization filter bounds the sort (no index orders closed_at).
        let rows=sqlx::query!("/*cp:tenancy_invitations*/ SELECT id,email,role,state,invited_by,created_at,expires_at,delivery FROM public.invitation WHERE organization_id=$1 AND (state='pending' OR closed_at>now()-interval '30 days') ORDER BY (state='pending') DESC,closed_at DESC,created_at DESC,id DESC LIMIT $2",organization,LIST_LIMIT).fetch_all(&mut *tx).await.map_err(TenancyError::db)?;
        let rows = rows
            .into_iter()
            .map(|r| Row {
                id: r.id,
                email: r.email,
                role: r.role,
                state: r.state,
                invited_by: r.invited_by,
                created_at: r.created_at,
                expires_at: r.expires_at,
                delivery: r.delivery,
            })
            .collect();
        let list = views(&mut tx, rows).await?;
        tx.commit().await.map_err(TenancyError::db)?;
        Ok(list)
    }

    /// 409 for a live invitation to the same address, then limits, then budgets.
    /// An address under a registry hold gets the same 201; the worker holds its
    /// letter back until the operator decides (OpenAPI `createInvitation`).
    pub async fn create_invitation(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        email: &EmailForms,
        role: Role,
        plan: &dyn PlanInterface,
    ) -> Result<InvitationView, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let guard = enter(&mut tx, digest, rule, organization, None).await?;
        guard.step_up(rule.needs_step_up(None, Some(role)))?;
        expire_due(&mut tx, organization).await?;
        let live=sqlx::query!("/*cp:tenancy_invitation_live*/ SELECT id FROM public.invitation WHERE organization_id=$1 AND email_canonical=$2 AND state='pending'",organization,email.canonical()).fetch_optional(&mut *tx).await.map_err(TenancyError::db)?;
        if live.is_some() {
            return Err(TenancyError::AlreadyExists);
        }
        budget::seats(&mut tx, organization).await?;
        let per_day = letters_per_day(&mut tx, organization, plan).await?;
        budget::letters(&mut tx, organization, guard.caller, per_day).await?;
        let id=sqlx::query!("/*cp:tenancy_invitation_insert*/ INSERT INTO public.invitation (organization_id,email,email_canonical,role,invited_by) VALUES ($1,$2,$3,$4,$5) RETURNING id",organization,email.raw(),email.canonical(),role.as_str(),guard.caller).fetch_one(&mut *tx).await.map_err(TenancyError::db)?.id;
        queue_letter(&mut tx, &self.keys, id, organization, email).await?;
        audit::record(
            &mut tx,
            organization,
            guard.caller,
            Action::MemberInvited,
            id,
        )
        .await?;
        let view = one(&mut tx, organization, id).await?;
        commit(tx).await?;
        Ok(view)
    }

    /// A closed invitation is 409 `invalid_state`; another organization's is 404.
    pub async fn revoke_invitation(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        invitation: Uuid,
    ) -> Result<(), TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let guard = enter(&mut tx, digest, rule, organization, None).await?;
        expire_due(&mut tx, organization).await?;
        if lock(&mut tx, organization, invitation).await? != InvitationState::Pending {
            return Err(TenancyError::InvalidState);
        }
        guard.step_up(rule.needs_step_up(None, None))?;
        sqlx::query!("/*cp:tenancy_invitation_revoke*/ UPDATE public.invitation SET state='revoked',closed_at=now() WHERE id=$1",invitation).execute(&mut *tx).await.map_err(TenancyError::db)?;
        retire(&mut tx, &[invitation]).await?;
        let action = Action::InvitationRevoked;
        audit::record(&mut tx, organization, guard.caller, action, invitation).await?;
        commit(tx).await
    }

    /// A new letter under the same budgets; its token replaces the previous
    /// ones when it is sent, not now (ADR-0003 п. 9).
    pub async fn resend_invitation(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        invitation: Uuid,
        plan: &dyn PlanInterface,
    ) -> Result<InvitationView, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let guard = enter(&mut tx, digest, rule, organization, None).await?;
        expire_due(&mut tx, organization).await?;
        if lock(&mut tx, organization, invitation).await? != InvitationState::Pending {
            return Err(TenancyError::InvalidState);
        }
        guard.step_up(rule.needs_step_up(None, None))?;
        budget::resend_interval(&mut tx, invitation).await?;
        let per_day = letters_per_day(&mut tx, organization, plan).await?;
        budget::letters(&mut tx, organization, guard.caller, per_day).await?;
        let row=sqlx::query!("/*cp:tenancy_invitation_requeue*/ UPDATE public.invitation SET delivery='queued' WHERE id=$1 RETURNING email",invitation).fetch_one(&mut *tx).await.map_err(TenancyError::db)?;
        let raw = row.email.ok_or(TenancyError::InvalidState)?;
        let email = EmailForms::parse(&raw).map_err(|_| crate::auth::AuthError::stored())?;
        queue_letter(&mut tx, &self.keys, invitation, organization, &email).await?;
        let action = Action::InvitationResent;
        audit::record(&mut tx, organization, guard.caller, action, invitation).await?;
        let view = one(&mut tx, organization, invitation).await?;
        commit(tx).await?;
        Ok(view)
    }
}
