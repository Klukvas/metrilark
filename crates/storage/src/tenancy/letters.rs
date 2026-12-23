//! Letters to a member whose role was lowered or who was removed (ADR-0003
//! п. 11), and to owners and admins when the organization's deletion is
//! requested or cancelled (ADR-0007 п. 3), the auto-deletion letters to
//! owners on day 60 and when the system schedules it (ADR-0007 п. 15), and
//! the quota and anomaly letters (ADR-0004 п. 11) and the SDK deprecation
//! letters (4-08): outside every budget, one outbox row by `user_id`, the
//! address read at send time. A tombstone gets none.
use super::TenancyError;
use crate::auth::transaction::{self, Tx};
use metrilark_identity::{EmailForms, SessionKeys};
use uuid::Uuid;

#[derive(Debug, Clone, Copy)]
pub(crate) enum Letter {
    Demoted,
    Removed,
    DeletionScheduled,
    DeletionCancelled,
    QuotaReached80,
    QuotaReached100,
    QuotaStopped,
    QuotaTrialStopped,
    /// About one project: the row carries it, the letter names it.
    QuotaAnomaly(Uuid),
    /// Two adjacent closed paid windows above 100 % on one plan (3-11).
    QuotaUpgradeSuggest,
    /// Day 60 of an unpaid cycle: deletion in 30 days at the earliest.
    AutoDeletionWarning,
    /// The system scheduled the deletion of an unpaid organization.
    AutoDeletionScheduled,
    /// A project still sends an SDK version near its end of support (4-08).
    SdkDeprecation,
}

pub(crate) async fn queue(
    tx: &mut Tx<'_>,
    keys: &SessionKeys,
    letter: Letter,
    user: Uuid,
    organization: Uuid,
) -> Result<(), TenancyError> {
    let Some(mac) = address_mac(tx, keys, user).await? else {
        return Ok(());
    };
    match letter {
        Letter::Demoted => {
            sqlx::query!("/*cp:tenancy_letter_demoted*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) VALUES ('membership.demoted',$1,$2,$3)",user,organization,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
        Letter::Removed => {
            sqlx::query!("/*cp:tenancy_letter_removed*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) VALUES ('membership.removed',$1,$2,$3)",user,organization,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
        Letter::DeletionScheduled => {
            sqlx::query!("/*cp:tenancy_letter_deletion_scheduled*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) VALUES ('organization.deletion_scheduled',$1,$2,$3)",user,organization,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
        Letter::DeletionCancelled => {
            sqlx::query!("/*cp:tenancy_letter_deletion_cancelled*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) VALUES ('organization.deletion_cancelled',$1,$2,$3)",user,organization,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
        Letter::QuotaReached80 => {
            sqlx::query!("/*cp:quota_letter_reached_eighty*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) VALUES ('quota.reached_80',$1,$2,$3)",user,organization,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
        Letter::QuotaReached100 => {
            sqlx::query!("/*cp:quota_letter_reached_hundred*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) VALUES ('quota.reached_100',$1,$2,$3)",user,organization,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
        Letter::QuotaStopped => {
            sqlx::query!("/*cp:quota_letter_stopped*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) VALUES ('quota.stopped',$1,$2,$3)",user,organization,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
        Letter::QuotaTrialStopped => {
            sqlx::query!("/*cp:quota_letter_trial_stopped*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) VALUES ('quota.trial_stopped',$1,$2,$3)",user,organization,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
        Letter::QuotaUpgradeSuggest => {
            sqlx::query!("/*cp:quota_letter_upgrade_suggest*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) VALUES ('quota.upgrade_suggest',$1,$2,$3)",user,organization,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
        Letter::AutoDeletionWarning => {
            sqlx::query!("/*cp:tenancy_letter_auto_deletion_warning*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) VALUES ('organization.auto_deletion_warning',$1,$2,$3)",user,organization,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
        Letter::AutoDeletionScheduled => {
            sqlx::query!("/*cp:tenancy_letter_auto_deletion_scheduled*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) VALUES ('organization.auto_deletion_scheduled',$1,$2,$3)",user,organization,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
        Letter::SdkDeprecation => {
            sqlx::query!("/*cp:sdk_deprecation_letter*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) VALUES ('sdk.deprecation',$1,$2,$3)",user,organization,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
        Letter::QuotaAnomaly(project) => {
            sqlx::query!("/*cp:quota_letter_anomaly*/ INSERT INTO public.notification_outbox (kind,user_id,organization_id,project_id,recipient_limit_hmac) VALUES ('quota.anomaly',$1,$2,$3,$4)",user,organization,project,mac.as_slice()).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
    }
    Ok(())
}

/// One letter to every owner and admin of the organization, in user id order.
pub(crate) async fn queue_to_managers(
    tx: &mut Tx<'_>,
    keys: &SessionKeys,
    letter: Letter,
    organization: Uuid,
) -> Result<(), TenancyError> {
    let managers: Vec<Uuid>=sqlx::query!("/*cp:tenancy_deletion_recipients*/ SELECT user_id FROM public.membership WHERE organization_id=$1 AND role IN ('owner','admin') ORDER BY user_id",organization).fetch_all(&mut **tx).await.map_err(TenancyError::db)?.into_iter().map(|r| r.user_id).collect();
    for user in managers {
        queue(tx, keys, letter, user, organization).await?;
    }
    Ok(())
}

/// One letter to every owner of the organization, in user id order: the
/// anomaly letter (ADR-0004 п. 11) and the auto-deletion letters (ADR-0007
/// п. 15) go to owners only.
pub(crate) async fn queue_to_owners(
    tx: &mut Tx<'_>,
    keys: &SessionKeys,
    letter: Letter,
    organization: Uuid,
) -> Result<(), TenancyError> {
    let owners: Vec<Uuid>=sqlx::query!("/*cp:quota_letter_owners*/ SELECT user_id FROM public.membership WHERE organization_id=$1 AND role='owner' ORDER BY user_id",organization).fetch_all(&mut **tx).await.map_err(TenancyError::db)?.into_iter().map(|r| r.user_id).collect();
    for user in owners {
        queue(tx, keys, letter, user, organization).await?;
    }
    Ok(())
}

/// Pending letters of this organization to a removed member are cancelled
/// (data-model `notification_outbox`: «отменяются при member.removed»).
pub(crate) async fn cancel_for_member(
    tx: &mut Tx<'_>,
    user: Uuid,
    organization: Uuid,
) -> Result<(), TenancyError> {
    sqlx::query!("/*cp:tenancy_member_letters_cancel*/ UPDATE public.notification_outbox SET state='cancelled' WHERE user_id=$1 AND organization_id=$2 AND state IN ('pending','deferred','sending')",user,organization).execute(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(())
}

/// The address-budget HMAC of the member's current address, or None for a
/// deleted or held user, who gets no letters.
async fn address_mac(
    tx: &mut Tx<'_>,
    keys: &SessionKeys,
    user: Uuid,
) -> Result<Option<[u8; 32]>, TenancyError> {
    let row = sqlx::query!(
        "/*cp:tenancy_member_address*/ SELECT email,state FROM public.user WHERE id=$1",
        user
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(TenancyError::db)?;
    let Some(email) = row.filter(|r| r.state == "active").and_then(|r| r.email) else {
        return Ok(None);
    };
    if transaction::held(tx, user).await? {
        return Ok(None);
    }
    let email = EmailForms::parse(&email).map_err(|_| crate::auth::AuthError::stored())?;
    Ok(Some(keys.limit_mac(email.limit())))
}
