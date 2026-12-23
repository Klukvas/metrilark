//! Closing invitations: whatever closes one — acceptance, revocation, expiry or
//! a scheduled organization deletion — also kills its tokens and cancels its
//! letters still waiting in the outbox (ADR-0003 п. 9).
//!
//! Lock order: the organization row (callers hold it), then invitation rows,
//! then their outbox rows. The mail worker takes one invitation row, then its
//! outbox row, so the two never wait on each other in a cycle.
use super::TenancyError;
use crate::auth::transaction::Tx;
use uuid::Uuid;

/// Tokens of these invitations stop working, their pending letters are cancelled.
pub(crate) async fn retire(tx: &mut Tx<'_>, invitations: &[Uuid]) -> Result<(), TenancyError> {
    if invitations.is_empty() {
        return Ok(());
    }
    sqlx::query!("/*cp:tenancy_invitation_tokens_consume*/ UPDATE public.one_time_token SET consumed_at=now() WHERE invitation_id=ANY($1) AND consumed_at IS NULL",invitations).execute(&mut **tx).await.map_err(TenancyError::db)?;
    sqlx::query!("/*cp:tenancy_invitation_letters_cancel*/ UPDATE public.notification_outbox SET state='cancelled' WHERE invitation_id=ANY($1) AND state IN ('pending','deferred','sending')",invitations).execute(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(())
}

/// Stores `expired` for pending invitations of the organization past their
/// expiry, so limits and the pending-address uniqueness see only live ones.
/// The expiry moment is the close moment.
pub(crate) async fn expire_due(tx: &mut Tx<'_>, organization: Uuid) -> Result<(), TenancyError> {
    let expired: Vec<Uuid>=sqlx::query!("/*cp:tenancy_invitations_expire*/ UPDATE public.invitation SET state='expired',closed_at=expires_at WHERE organization_id=$1 AND state='pending' AND expires_at<=now() RETURNING id",organization).fetch_all(&mut **tx).await.map_err(TenancyError::db)?.into_iter().map(|r| r.id).collect();
    retire(tx, &expired).await
}

/// Revokes every pending invitation of the organization in the caller's
/// transaction and returns their ids. Part B calls it when an organization
/// enters `deleting.scheduled` (ADR-0003 п. 11): the caller holds the
/// organization row and writes the audit with the actor it knows.
pub async fn revoke_pending_for_organization(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    organization: Uuid,
) -> Result<Vec<Uuid>, TenancyError> {
    expire_due(tx, organization).await?;
    let revoked: Vec<Uuid>=sqlx::query!("/*cp:tenancy_invitations_revoke_all*/ UPDATE public.invitation SET state='revoked',closed_at=now() WHERE organization_id=$1 AND state='pending' RETURNING id",organization).fetch_all(&mut **tx).await.map_err(TenancyError::db)?.into_iter().map(|r| r.id).collect();
    retire(tx, &revoked).await?;
    Ok(revoked)
}
