//! The invited side: lookup and acceptance by token (ADR-0003 п. 9).
//!
//! Every dead end — unknown, used or expired token, a closed invitation, a
//! deleted organization, an address under a registry hold — is the same
//! `token_invalid`, so the anonymous lookup tells a stranger nothing.
//! Lock order: organization row, invitation row, then the user row.
use super::access::{member_role, org_state};
use super::audit::{self, Action};
use super::guard::{self, bump, commit};
use super::invitation_budget;
use super::invitation_close::retire;
use super::invitations::InvitationLookup;
use super::orgs::memberships_room;
use super::{PgTenancy, TenancyError, stored_role};
use crate::auth::transaction::{self, SignInMethod, Tx};
use crate::auth::{AuthError, NewSession, SessionView};
use chrono::{DateTime, Utc};
use metrilark_control::authz::{Denial, OrgState, Role};
use metrilark_control::invitation::SEATS_PER_ORGANIZATION;
use metrilark_identity::{EmailForms, SessionDigest, StoredPassword, TokenDigest};
use uuid::Uuid;

/// A pending, unexpired invitation behind a live token.
struct Live {
    id: Uuid,
    organization: Uuid,
    email: EmailForms,
    role: Role,
    expires_at: DateTime<Utc>,
    state: OrgState,
}

/// The invitation a live token points to. `lock` takes the organization row,
/// then the invitation row, as every acceptance must.
async fn live(tx: &mut Tx<'_>, token: &TokenDigest, lock: bool) -> Result<Live, TenancyError> {
    let row=sqlx::query!("/*cp:tenancy_invitation_token*/ SELECT kind,invitation_id FROM public.one_time_token WHERE token_hash=$1 AND consumed_at IS NULL AND expires_at>now()",token.as_bytes().as_slice()).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.ok_or(TenancyError::TokenInvalid)?;
    let id = row
        .invitation_id
        .filter(|_| row.kind == "invitation")
        .ok_or(TenancyError::TokenInvalid)?;
    let organization=sqlx::query!("/*cp:tenancy_invitation_organization*/ SELECT organization_id FROM public.invitation WHERE id=$1",id).fetch_one(&mut **tx).await.map_err(TenancyError::db)?.organization_id;
    let state = org_state(tx, organization, lock).await?;
    let invitation = invitation(tx, id, lock).await?;
    let now = invitation.server_now.ok_or(TenancyError::Unavailable)?;
    if invitation.state != "pending" || invitation.expires_at <= now || state == OrgState::Gone {
        return Err(TenancyError::TokenInvalid);
    }
    let raw = invitation.email.ok_or(TenancyError::TokenInvalid)?;
    let email = EmailForms::parse(&raw).map_err(|_| AuthError::stored())?;
    if address_held(tx, &email).await? {
        return Err(TenancyError::TokenInvalid);
    }
    Ok(Live {
        id,
        organization,
        email,
        role: stored_role(&invitation.role)?,
        expires_at: invitation.expires_at,
        state,
    })
}

struct InvitationRow {
    email: Option<String>,
    role: String,
    state: String,
    expires_at: DateTime<Utc>,
    server_now: Option<DateTime<Utc>>,
}

/// The anonymous lookup never locks; acceptance does.
async fn invitation(tx: &mut Tx<'_>, id: Uuid, lock: bool) -> Result<InvitationRow, TenancyError> {
    Ok(if lock {
        let r=sqlx::query!("/*cp:tenancy_invitation_accept_lock*/ SELECT email,role,state,expires_at,now() AS server_now FROM public.invitation WHERE id=$1 FOR UPDATE",id).fetch_one(&mut **tx).await.map_err(TenancyError::db)?;
        InvitationRow {
            email: r.email,
            role: r.role,
            state: r.state,
            expires_at: r.expires_at,
            server_now: r.server_now,
        }
    } else {
        let r=sqlx::query!("/*cp:tenancy_invitation_read*/ SELECT email,role,state,expires_at,now() AS server_now FROM public.invitation WHERE id=$1",id).fetch_one(&mut **tx).await.map_err(TenancyError::db)?;
        InvitationRow {
            email: r.email,
            role: r.role,
            state: r.state,
            expires_at: r.expires_at,
            server_now: r.server_now,
        }
    })
}

/// The account of the address, if any (state `active`; a deleted one has no address).
async fn account(tx: &mut Tx<'_>, email: &EmailForms) -> Result<Option<Uuid>, TenancyError> {
    Ok(sqlx::query!("/*cp:auth_email_owner*/ SELECT id FROM public.user WHERE email_canonical=$1 AND state='active'",email.canonical()).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.map(|r| r.id))
}

/// Invitations to the address of a user under a registry hold are closed
/// (data-model `registry_hold`, gate N3-11).
async fn address_held(tx: &mut Tx<'_>, email: &EmailForms) -> Result<bool, TenancyError> {
    match account(tx, email).await? {
        Some(user) => Ok(transaction::held(tx, user).await?),
        None => Ok(false),
    }
}

/// The token itself is spent here: a parallel acceptance that lost the race
/// finds it consumed and gets `token_invalid`.
async fn consume(tx: &mut Tx<'_>, token: &TokenDigest) -> Result<(), TenancyError> {
    sqlx::query!("/*cp:tenancy_invitation_token_consume*/ UPDATE public.one_time_token SET consumed_at=now() WHERE token_hash=$1 AND consumed_at IS NULL AND expires_at>now() AND kind='invitation' RETURNING id",token.as_bytes().as_slice()).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.ok_or(TenancyError::TokenInvalid)?;
    Ok(())
}

/// Membership, the closed invitation, `authz_version` and audit, atomically.
async fn join(
    tx: &mut Tx<'_>,
    token: &TokenDigest,
    live: &Live,
    user: Uuid,
) -> Result<(), TenancyError> {
    memberships_room(tx, user).await?;
    // The invitation already holds one of the seats it now turns into a member.
    if invitation_budget::members(tx, live.organization).await? >= SEATS_PER_ORGANIZATION {
        return Err(TenancyError::LimitExceeded);
    }
    consume(tx, token).await?;
    sqlx::query!("/*cp:tenancy_member_insert*/ INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,$3)",live.organization,user,live.role.as_str()).execute(&mut **tx).await.map_err(TenancyError::db)?;
    close_accepted(tx, live.id).await?;
    bump(tx, &[user]).await?;
    let action = Action::InvitationAccepted;
    audit::record(tx, live.organization, user, action, live.id).await
}

async fn close_accepted(tx: &mut Tx<'_>, invitation: Uuid) -> Result<(), TenancyError> {
    sqlx::query!("/*cp:tenancy_invitation_accepted*/ UPDATE public.invitation SET state='accepted',closed_at=now() WHERE id=$1",invitation).execute(&mut **tx).await.map_err(TenancyError::db)?;
    retire(tx, &[invitation]).await
}

fn open(live: &Live) -> Result<(), TenancyError> {
    match live.state {
        OrgState::Active => Ok(()),
        OrgState::Deleting => Err(Denial::OrganizationDeleting.into()),
        OrgState::Gone => Err(TenancyError::TokenInvalid),
    }
}

impl PgTenancy {
    /// What the holder of a live token may see. Changes nothing.
    pub async fn lookup_invitation(
        &self,
        token: &TokenDigest,
    ) -> Result<InvitationLookup, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let live = live(&mut tx, token, false).await?;
        let name=sqlx::query!("/*cp:tenancy_org_view*/ SELECT name,lifecycle_state,created_at FROM public.organization WHERE id=$1",live.organization).fetch_one(&mut *tx).await.map_err(TenancyError::db)?.name.ok_or(TenancyError::TokenInvalid)?;
        let account_exists = account(&mut tx, &live.email).await?.is_some();
        tx.commit().await.map_err(TenancyError::db)?;
        Ok(InvitationLookup {
            organization_name: name,
            role: live.role,
            email: live.email,
            expires_at: live.expires_at,
            account_exists,
        })
    }

    /// A signed-in user whose confirmed address is the invited one joins.
    /// Already a member: the token is spent and the answer is `already_exists`.
    pub async fn accept_invitation(
        &self,
        token: &TokenDigest,
        session: &SessionDigest,
    ) -> Result<(), TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let (caller, _) = guard::session(&mut tx, session).await?;
        let live = live(&mut tx, token, true).await?;
        open(&live)?;
        let user = transaction::user(&mut tx, caller).await?;
        if user.email.canonical() != live.email.canonical() {
            return Err(TenancyError::EmailMismatch);
        }
        if member_role(&mut tx, live.organization, caller)
            .await?
            .is_some()
        {
            consume(&mut tx, token).await?;
            close_accepted(&mut tx, live.id).await?;
            audit::record(
                &mut tx,
                live.organization,
                caller,
                Action::InvitationAccepted,
                live.id,
            )
            .await?;
            commit(tx).await?;
            return Err(TenancyError::AlreadyExists);
        }
        join(&mut tx, token, &live, caller).await?;
        commit(tx).await
    }

    /// A new user: the link proves the address, so the account is confirmed
    /// at once. An existing account is `login_required` and the token stays.
    pub async fn accept_invitation_new(
        &self,
        token: &TokenDigest,
        password: &StoredPassword,
        name: Option<&str>,
        new: &NewSession,
    ) -> Result<SessionView, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let live = live(&mut tx, token, true).await?;
        open(&live)?;
        let created = crate::auth::tokens::new_user(
            &mut tx,
            live.email.raw(),
            live.email.canonical(),
            name,
            password,
        )
        .await?;
        let user = created.ok_or(TenancyError::LoginRequired)?;
        join(&mut tx, token, &live, user).await?;
        let owner = transaction::user(&mut tx, user).await?;
        transaction::event(&mut tx, owner.id, "login.succeeded").await?;
        let session =
            transaction::create_session(&mut tx, owner, new, SignInMethod::Password).await?;
        commit(tx).await?;
        Ok(session)
    }
}
