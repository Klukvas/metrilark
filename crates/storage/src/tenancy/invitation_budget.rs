//! Limits and letter budgets of invitations, checked in the transaction that
//! queues the letter (ADR-0003 п. 8). The organization budget is serialized by
//! the organization row the guard holds; the sender budget spans organizations,
//! so it takes an advisory lock of its own. The recipient budget is the
//! worker's: it never refuses, it only defers (mail/invitation.rs).
use super::{RateScope, TenancyError};
use crate::auth::transaction::{self, Tx};
use chrono::{DateTime, Duration, Utc};
use metrilark_control::invitation::{
    LETTERS_PER_SENDER_PER_DAY, PENDING_PER_ORGANIZATION, RESEND_INTERVAL_MINUTES,
    SEATS_PER_ORGANIZATION, budget_retry_after,
};
use uuid::Uuid;

/// Advisory-lock namespace of the sender budget (1-04 uses 10401..10404).
const SENDER_LOCK: i32 = 10501;

fn cap(limit: usize) -> Result<i64, TenancyError> {
    i64::try_from(limit).map_err(|_| TenancyError::Unavailable)
}

/// 409 `limit_exceeded`: 50 pending invitations, or 500 members and pending
/// invitations together, so `listMembers` never cuts the team.
pub(crate) async fn seats(tx: &mut Tx<'_>, organization: Uuid) -> Result<(), TenancyError> {
    let seats = cap(SEATS_PER_ORGANIZATION)?;
    let pending=sqlx::query!("/*cp:tenancy_invitations_pending*/ SELECT id FROM public.invitation WHERE organization_id=$1 AND state='pending' LIMIT $2",organization,seats).fetch_all(&mut **tx).await.map_err(TenancyError::db)?.len();
    if pending >= PENDING_PER_ORGANIZATION {
        return Err(TenancyError::LimitExceeded);
    }
    let members = members(tx, organization).await?;
    if members + pending >= SEATS_PER_ORGANIZATION {
        return Err(TenancyError::LimitExceeded);
    }
    Ok(())
}

/// Members of the organization, counted up to the seat limit.
pub(crate) async fn members(tx: &mut Tx<'_>, organization: Uuid) -> Result<usize, TenancyError> {
    let seats = cap(SEATS_PER_ORGANIZATION)?;
    Ok(sqlx::query!("/*cp:tenancy_members_cap*/ SELECT user_id FROM public.membership WHERE organization_id=$1 LIMIT $2",organization,seats).fetch_all(&mut **tx).await.map_err(TenancyError::db)?.len())
}

/// 429 `rate_limited`: the organization's daily letters (the plan decides how
/// many), then the sender's across organizations. Letters are counted by the
/// outbox rows that may still go out; a letter of a revoked invitation that
/// was cancelled before sending no longer counts (ADR-0003 п. 9).
pub(crate) async fn letters(
    tx: &mut Tx<'_>,
    organization: Uuid,
    sender: Uuid,
    organization_per_day: u32,
) -> Result<(), TenancyError> {
    let now = transaction::now(tx).await?;
    let queued: Vec<DateTime<Utc>>=sqlx::query!("/*cp:tenancy_invitation_letters_org*/ SELECT created_at FROM public.notification_outbox WHERE organization_id=$1 AND kind='invitation' AND created_at>now()-interval '24 hours' AND state NOT IN ('cancelled','failed') ORDER BY created_at",organization).fetch_all(&mut **tx).await.map_err(TenancyError::db)?.into_iter().map(|r| r.created_at).collect();
    let limit = usize::try_from(organization_per_day).map_err(|_| TenancyError::Unavailable)?;
    exceeded(&queued, limit, now, RateScope::Organization)?;
    // The lock bucket is the key's first four bytes. UUIDv7 starts with time,
    // so its random tail goes first to spread senders over buckets.
    let mut key = [0u8; 32];
    key[..4].copy_from_slice(&sender.as_bytes()[12..16]);
    transaction::lock_budget(tx, &key, SENDER_LOCK).await?;
    // Every queued letter leaves an audit entry by its sender in the same
    // transaction; the outbox row has no column for the sender.
    let sent: Vec<DateTime<Utc>>=sqlx::query!("/*cp:tenancy_invitation_letters_sender*/ SELECT at FROM public.audit_event WHERE actor_user_id=$1 AND action IN ('member.invited','invitation.resent') AND at>now()-interval '24 hours' ORDER BY at",sender).fetch_all(&mut **tx).await.map_err(TenancyError::db)?.into_iter().map(|r| r.at).collect();
    exceeded(&sent, LETTERS_PER_SENDER_PER_DAY, now, RateScope::Sender)
}

/// 429 `rate_limited`, `scope: invitation`: one letter of an invitation an hour.
pub(crate) async fn resend_interval(tx: &mut Tx<'_>, invitation: Uuid) -> Result<(), TenancyError> {
    let now = transaction::now(tx).await?;
    let recent: Vec<DateTime<Utc>>=sqlx::query!("/*cp:tenancy_invitation_letters_recent*/ SELECT created_at FROM public.notification_outbox WHERE invitation_id=$1 AND created_at>now()-interval '1 hour' AND state NOT IN ('cancelled','failed') ORDER BY created_at",invitation).fetch_all(&mut **tx).await.map_err(TenancyError::db)?.into_iter().map(|r| r.created_at).collect();
    let window = Duration::minutes(RESEND_INTERVAL_MINUTES);
    match budget_retry_after(&recent, 1, window, now) {
        Some(retry_after) => Err(TenancyError::RateLimited {
            retry_after,
            scope: RateScope::Invitation,
        }),
        None => Ok(()),
    }
}

fn exceeded(
    times: &[DateTime<Utc>],
    limit: usize,
    now: DateTime<Utc>,
    scope: RateScope,
) -> Result<(), TenancyError> {
    match budget_retry_after(times, limit, Duration::hours(24), now) {
        Some(retry_after) => Err(TenancyError::RateLimited { retry_after, scope }),
        None => Ok(()),
    }
}
