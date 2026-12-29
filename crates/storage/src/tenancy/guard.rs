//! The transactional half of authorization: every membership or organization
//! change starts here, so the matrix decision and the write see the same rows.
//!
//! Lock order (ADR-0003 п. 16, shared with account deletion): owner rows of the
//! organization's `membership`, then the organization row (the
//! `membership_owner_serialize` trigger takes it too), then `user` rows for
//! `authz_version` in id order. The caller's own `user` row is never locked
//! first, so two owners changing each other cannot deadlock.
use super::access::{member_role, org_state};
use super::{TenancyError, stored_role};
use crate::auth::transaction::{self, Tx};
use metrilark_control::authz::{Facts, OrgState, Role, Rule};
use metrilark_identity::SessionDigest;
use sqlx::Error;
use uuid::Uuid;

pub(crate) struct Guard {
    pub caller: Uuid,
    /// Owners of the organization, locked until COMMIT.
    pub owners: Vec<Uuid>,
    reauth_fresh: bool,
}
impl Guard {
    /// Asked last, after the object check (contracts/README «Решения 0-14»).
    pub fn step_up(&self, required: bool) -> Result<(), TenancyError> {
        if required && !self.reauth_fresh {
            return Err(TenancyError::ReauthenticationRequired);
        }
        Ok(())
    }
    pub fn last_owner(&self, user: Uuid) -> bool {
        self.owners == [user]
    }
}

/// The session as this transaction sees it: live, its user active and not held.
pub(crate) async fn session(
    tx: &mut Tx<'_>,
    digest: &SessionDigest,
) -> Result<(Uuid, bool), TenancyError> {
    let row=sqlx::query!("/*cp:tenancy_session_check*/ SELECT user_id,reauth_at,now() AS server_now FROM public.auth_session WHERE id_hash=$1 AND revoked_at IS NULL AND idle_expires_at>now() AND absolute_expires_at>now()",digest.as_bytes().as_slice()).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.ok_or(TenancyError::Unauthorized)?;
    active_user(tx, row.user_id).await?;
    let now = row.server_now.ok_or(TenancyError::Unavailable)?;
    let fresh = row.reauth_at + chrono::Duration::minutes(10) > now;
    Ok((row.user_id, fresh))
}

/// 401 for a user who is deleted, disabled or held.
pub(crate) async fn active_user(tx: &mut Tx<'_>, id: Uuid) -> Result<(), TenancyError> {
    let user = sqlx::query!(
        "/*cp:tenancy_user_state*/ SELECT state FROM public.user WHERE id=$1",
        id
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(TenancyError::db)?;
    if user.is_none_or(|u| u.state != "active") || transaction::held(tx, id).await? {
        return Err(TenancyError::Unauthorized);
    }
    Ok(())
}

pub(crate) async fn enter(
    tx: &mut Tx<'_>,
    digest: &SessionDigest,
    rule: &Rule,
    organization: Uuid,
    acting_on: Option<Uuid>,
) -> Result<Guard, TenancyError> {
    let (caller, reauth_fresh) = session(tx, digest).await?;
    let acting_on_self = acting_on == Some(caller);
    // A non-member is refused before any lock on a foreign organization.
    if member_role(tx, organization, caller).await?.is_none() {
        rule.admit(Facts {
            role: None,
            state: OrgState::Gone,
            acting_on_self,
        })?;
    }
    let owners=sqlx::query!("/*cp:tenancy_owner_lock*/ SELECT user_id FROM public.membership WHERE organization_id=$1 AND role='owner' ORDER BY user_id FOR UPDATE",organization).fetch_all(&mut **tx).await.map_err(TenancyError::db)?.into_iter().map(|r| r.user_id).collect();
    let state = org_state(tx, organization, true).await?;
    let role = member_role(tx, organization, caller).await?;
    rule.admit(Facts {
        role,
        state,
        acting_on_self,
    })?;
    Ok(Guard {
        caller,
        owners,
        reauth_fresh,
    })
}

/// The target's membership, locked. 404 when they are not a member.
pub(crate) async fn target(
    tx: &mut Tx<'_>,
    organization: Uuid,
    user: Uuid,
) -> Result<(Role, chrono::DateTime<chrono::Utc>), TenancyError> {
    let row=sqlx::query!("/*cp:tenancy_member_lock*/ SELECT role,joined_at FROM public.membership WHERE organization_id=$1 AND user_id=$2 FOR UPDATE",organization,user).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.ok_or(TenancyError::NotFound)?;
    Ok((stored_role(&row.role)?, row.joined_at))
}

/// Raises `authz_version` of every user whose access changed, one row at a time
/// in id order, in the same transaction as the change (ADR-0003 п. 6).
pub(crate) async fn bump(tx: &mut Tx<'_>, users: &[Uuid]) -> Result<(), TenancyError> {
    let mut ordered = users.to_vec();
    ordered.sort_unstable();
    ordered.dedup();
    for user in ordered {
        sqlx::query!("/*cp:tenancy_authz_bump*/ UPDATE public.user SET authz_version=authz_version+1 WHERE id=$1",user).execute(&mut **tx).await.map_err(TenancyError::db)?;
    }
    Ok(())
}

/// COMMIT runs the deferred `membership_last_owner` trigger. Its SQLSTATE 23514
/// is the only check that can fire at COMMIT here, so it is the contract's
/// `last_owner`; the in-transaction check usually answers first.
pub(crate) async fn commit(tx: Tx<'_>) -> Result<(), TenancyError> {
    match tx.commit().await {
        Ok(()) => Ok(()),
        Err(Error::Database(error)) if error.code().as_deref() == Some("23514") => {
            Err(TenancyError::LastOwner)
        }
        Err(error) => Err(TenancyError::db(error)),
    }
}

/// Bound connection occupancy while a lifecycle transaction waits behind a PUT.
pub(crate) async fn lifecycle_timeout(tx: &mut Tx<'_>) -> Result<(), TenancyError> {
    sqlx::query!("/*cp:tenancy_lifecycle_lock_timeout*/ SET LOCAL lock_timeout = '1s'")
        .execute(&mut **tx)
        .await
        .map_err(TenancyError::db)?;
    Ok(())
}
