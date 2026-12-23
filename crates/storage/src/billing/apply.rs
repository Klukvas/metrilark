//! The writes of one provider event (4-04 S6), inside the caller's
//! transaction: checkout close, subscription row, plan version, unpaid mark
//! and the deletion job's resume flag. Lock order: organization, then
//! subscription (the order of `lifecycle_schedule`), then the deletion job
//! (inside `lifecycle_subscription_resumed`, as in `lifecycle_cancel`).
use crate::auth::transaction::Tx;
use crate::tenancy::TenancyError;
use chrono::{DateTime, Utc};
use metrilark_billing::catalog::PlanKind;
use metrilark_billing::dates::{VersionStart, downgrade_start, first_paid_start, upgrade_start};
use metrilark_billing::state::{StoredState, StoredSubscription, SubscriptionRow, version_writes};
use metrilark_billing::webhook::{EventKind, ProviderRef};
use uuid::Uuid;

/// The organization an event is about, and its checkout when it names one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Located {
    pub organization: Uuid,
    pub checkout: Option<Uuid>,
}

/// Finds the organization by the provider reference the event carries; an
/// unknown type or reference locates nothing (200, inbox row, no action).
pub(super) async fn locate(
    tx: &mut Tx<'_>,
    provider: &str,
    kind: &EventKind,
) -> Result<Option<Located>, TenancyError> {
    match kind {
        EventKind::CheckoutCompleted { checkout_ref, .. }
        | EventKind::CheckoutFailed { checkout_ref, .. }
        | EventKind::CheckoutExpired { checkout_ref } => {
            let row=sqlx::query!("/*cp:billing_webhook_checkout*/ SELECT id,organization_id FROM public.checkout WHERE provider=$1 AND provider_session_ref=$2",provider,checkout_ref.as_str()).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
            Ok(row.map(|row| Located {
                organization: row.organization_id,
                checkout: Some(row.id),
            }))
        }
        EventKind::SubscriptionUpdated {
            subscription_ref, ..
        }
        | EventKind::SubscriptionResumed {
            subscription_ref, ..
        }
        | EventKind::SubscriptionCancelScheduled {
            subscription_ref, ..
        }
        | EventKind::SubscriptionCanceled {
            subscription_ref, ..
        } => {
            let holder = holder(tx, provider, subscription_ref).await?;
            Ok(holder.map(|organization| Located {
                organization,
                checkout: None,
            }))
        }
        EventKind::Unknown => Ok(None),
    }
}

/// The organization whose subscription row carries this provider reference.
pub(super) async fn holder(
    tx: &mut Tx<'_>,
    provider: &str,
    subscription_ref: &ProviderRef,
) -> Result<Option<Uuid>, TenancyError> {
    let row=sqlx::query!("/*cp:billing_webhook_subscription*/ SELECT organization_id FROM public.subscription WHERE provider=$1 AND provider_ref=$2",provider,subscription_ref.as_str()).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(row.map(|row| row.organization_id))
}

/// A locked subscription row and the provider that holds it.
pub(super) struct Locked {
    pub subscription: StoredSubscription,
    /// `subscription.provider`: a reference means something only to it.
    pub provider: Option<String>,
}

/// Locks the organization, then its subscription, and reads the row.
pub(super) async fn lock(
    tx: &mut Tx<'_>,
    organization: Uuid,
) -> Result<Option<Locked>, TenancyError> {
    sqlx::query!("/*cp:billing_webhook_lock_organization*/ SELECT id FROM public.organization WHERE id=$1 FOR UPDATE",organization).fetch_one(&mut **tx).await.map_err(TenancyError::db)?;
    let row=sqlx::query!("/*cp:billing_webhook_lock_subscription*/ SELECT plan_id,state,provider,provider_ref,past_due_since,current_period_end,canceled_at,cancel_at_period_end,scheduled_plan_id,updated_at FROM public.subscription WHERE organization_id=$1 FOR UPDATE",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    let Some(row) = row else { return Ok(None) };
    let state = StoredState::parse(&row.state).ok_or(TenancyError::Unavailable)?;
    let provider_ref = match row.provider_ref {
        Some(raw) => Some(ProviderRef::try_from(raw).map_err(|_| TenancyError::Unavailable)?),
        None => None,
    };
    Ok(Some(Locked {
        subscription: StoredSubscription {
            row: SubscriptionRow {
                plan_id: row.plan_id,
                state,
                provider_ref,
                past_due_since: row.past_due_since,
                current_period_end: row.current_period_end,
                canceled_at: row.canceled_at,
                cancel_at_period_end: row.cancel_at_period_end,
                scheduled_plan_id: row.scheduled_plan_id,
            },
            updated_at: row.updated_at,
        },
        provider: row.provider,
    }))
}

/// A checkout event ends its pending checkout; the URL goes with it. True
/// when this call closed it, false when it was already closed.
pub(super) async fn close_checkout(
    tx: &mut Tx<'_>,
    located: &Located,
    kind: &EventKind,
) -> Result<bool, TenancyError> {
    let Some(checkout) = located.checkout else {
        return Ok(false);
    };
    let closed = match kind {
        // A payment can land after the expiry timer: it is still a payment.
        EventKind::CheckoutCompleted { .. } => {
            sqlx::query!("/*cp:billing_webhook_checkout_completed*/ UPDATE public.checkout SET state='completed',url=NULL,error_code=NULL,terminal_at=now() WHERE id=$1 AND state IN ('pending','expired')",checkout).execute(&mut **tx).await.map_err(TenancyError::db)?.rows_affected()
        }
        EventKind::CheckoutFailed { error_code, .. } => {
            sqlx::query!("/*cp:billing_webhook_checkout_failed*/ UPDATE public.checkout SET state='failed',url=NULL,error_code=$2,terminal_at=now() WHERE id=$1 AND state='pending'",checkout,error_code.as_str()).execute(&mut **tx).await.map_err(TenancyError::db)?.rows_affected()
        }
        EventKind::CheckoutExpired { .. } => {
            sqlx::query!("/*cp:billing_webhook_checkout_expired*/ UPDATE public.checkout SET state='expired',url=NULL,terminal_at=now() WHERE id=$1 AND state='pending'",checkout).execute(&mut **tx).await.map_err(TenancyError::db)?.rows_affected()
        }
        _ => 0,
    };
    Ok(closed == 1)
}

/// Writes the subscription row; a paid row ends the unpaid mark, and a new
/// plan gets its version.
pub(super) async fn write(
    tx: &mut Tx<'_>,
    provider: &str,
    organization: Uuid,
    stored: Option<&StoredSubscription>,
    row: &SubscriptionRow,
) -> Result<(), TenancyError> {
    let state = row.state.as_str();
    let provider_ref = row.provider_ref.as_ref().map(ProviderRef::as_str);
    if stored.is_some() {
        sqlx::query!("/*cp:billing_webhook_subscription_update*/ UPDATE public.subscription SET plan_id=$2,state=$3,provider=$4,provider_ref=$5,past_due_since=$6,current_period_end=$7,canceled_at=$8,cancel_at_period_end=$9,scheduled_plan_id=$10,updated_at=now() WHERE organization_id=$1",organization,row.plan_id,state,provider,provider_ref,row.past_due_since,row.current_period_end,row.canceled_at,row.cancel_at_period_end,row.scheduled_plan_id.as_deref()).execute(&mut **tx).await.map_err(TenancyError::db)?;
    } else {
        sqlx::query!("/*cp:billing_webhook_subscription_insert*/ INSERT INTO public.subscription (organization_id,plan_id,state,provider,provider_ref,past_due_since,current_period_end,canceled_at,cancel_at_period_end,scheduled_plan_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",organization,row.plan_id,state,provider,provider_ref,row.past_due_since,row.current_period_end,row.canceled_at,row.cancel_at_period_end,row.scheduled_plan_id.as_deref()).execute(&mut **tx).await.map_err(TenancyError::db)?;
    }
    if row.state == StoredState::Active {
        sqlx::query!("/*cp:billing_webhook_paid*/ UPDATE public.organization SET unpaid_since=NULL WHERE id=$1 AND unpaid_since IS NOT NULL",organization).execute(&mut **tx).await.map_err(TenancyError::db)?;
    }
    let versions = version_writes(stored.map(|stored| &stored.row), row);
    if versions.confirm_plan {
        plan_version(tx, organization, &row.plan_id).await?;
    }
    if versions.override_schedule {
        // The dropped downgrade's version starts with the next window.
        let now = database_now(tx).await?;
        let start = downgrade_start(now).ok_or(TenancyError::Unavailable)?;
        insert_version(tx, organization, &row.plan_id, start).await?;
    }
    Ok(())
}

/// A confirmed plan the organization's latest version does not carry starts
/// a version: a larger plan now, a smaller one with the next window (S3
/// rule, `dates::{upgrade_start, downgrade_start}`), a first one in the
/// current hour (`dates::first_paid_start`).
async fn plan_version(
    tx: &mut Tx<'_>,
    organization: Uuid,
    plan_id: &str,
) -> Result<(), TenancyError> {
    let latest = latest_version(tx, organization).await?;
    if latest
        .as_ref()
        .is_some_and(|latest| latest.plan_id == plan_id)
    {
        return Ok(());
    }
    let terms = plan_terms(tx, plan_id).await?;
    let now = database_now(tx).await?;
    let start = version_start(latest.as_ref(), terms.included_events, now)
        .ok_or(TenancyError::Unavailable)?;
    insert_version(tx, organization, plan_id, start).await
}

/// When a confirmed plan's version starts. With no version at all every event
/// was refused so far, so the first one starts in the current hour
/// (`first_paid_start`) instead of the next one. `None` only past the last
/// date chrono represents.
fn version_start(
    latest: Option<&LatestVersion>,
    included_events: Option<i64>,
    now: DateTime<Utc>,
) -> Option<VersionStart> {
    let Some(latest) = latest else {
        return Some(first_paid_start(now));
    };
    let smaller =
        PlanKind::of(&latest.plan_id) == PlanKind::Paid && included_events < latest.included_events;
    if smaller {
        downgrade_start(now)
    } else {
        Some(upgrade_start(now))
    }
}

/// The organization's version with the highest number.
struct LatestVersion {
    version: i32,
    plan_id: String,
    included_events: Option<i64>,
}

async fn latest_version(
    tx: &mut Tx<'_>,
    organization: Uuid,
) -> Result<Option<LatestVersion>, TenancyError> {
    let latest=sqlx::query!("/*cp:billing_webhook_latest_version*/ SELECT version,plan_id,included_events FROM public.plan_version WHERE organization_id=$1 ORDER BY version DESC LIMIT 1",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(latest.map(|latest| LatestVersion {
        version: latest.version,
        plan_id: latest.plan_id,
        included_events: latest.included_events,
    }))
}

/// Whether the organization has any plan version. The trial version is
/// always number 1, so with one already there a trial start cannot insert
/// it: project creation asks this before it starts the trial.
pub(crate) async fn has_plan_version(
    tx: &mut Tx<'_>,
    organization: Uuid,
) -> Result<bool, TenancyError> {
    Ok(latest_version(tx, organization).await?.is_some())
}

/// The catalog terms a new version copies.
struct PlanTerms {
    included_events: Option<i64>,
    stop_point_pct: Option<i32>,
    trusted_stop_pct: Option<i32>,
    tolerance: Option<i64>,
    staging_limit: Option<i64>,
}

async fn plan_terms(tx: &mut Tx<'_>, plan_id: &str) -> Result<PlanTerms, TenancyError> {
    let terms=sqlx::query!("/*cp:billing_webhook_plan_terms*/ SELECT included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit FROM public.plan WHERE id=$1",plan_id).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.ok_or(TenancyError::Unavailable)?;
    Ok(PlanTerms {
        included_events: terms.included_events,
        stop_point_pct: terms.stop_point_pct,
        trusted_stop_pct: terms.trusted_stop_pct,
        tolerance: terms.tolerance,
        staging_limit: terms.staging_limit,
    })
}

/// The next version of the organization: `plan_id` with its catalog terms
/// from `start`. Versions are only inserted (`cp_api` S I): a later version
/// with the same start wins, as the plan view orders them by
/// (`effective_from`, `version`).
pub(super) async fn insert_version(
    tx: &mut Tx<'_>,
    organization: Uuid,
    plan_id: &str,
    start: VersionStart,
) -> Result<(), TenancyError> {
    let version = latest_version(tx, organization)
        .await?
        .map_or(1, |latest| latest.version + 1);
    let terms = plan_terms(tx, plan_id).await?;
    sqlx::query!("/*cp:billing_webhook_version_insert*/ INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",organization,version,start.effective_from,start.limits_effective_at,plan_id,terms.included_events,terms.stop_point_pct,terms.trusted_stop_pct,terms.tolerance,terms.staging_limit).execute(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(())
}

/// `resumed` clears the flag of the organization's current deletion job
/// only (ADR-0007 п. 6); `lifecycle_subscription_resumed` locks the job row
/// and no-ops for an earlier cycle. A `cancel_scheduled` echo never calls it,
/// so the flag stays.
pub(super) async fn resumed(tx: &mut Tx<'_>, organization: Uuid) -> Result<(), TenancyError> {
    let job=sqlx::query!("/*cp:billing_webhook_current_job*/ SELECT id,subscription_cancel_by_deletion FROM public.deletion_job WHERE organization_id=$1 AND kind='organization' ORDER BY requested_at DESC,id DESC LIMIT 1",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    if let Some(job) = job.filter(|job| job.subscription_cancel_by_deletion) {
        sqlx::query!(
            "/*cp:billing_webhook_resumed*/ SELECT public.lifecycle_subscription_resumed($1,$2)",
            organization,
            job.id
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(TenancyError::db)?;
    }
    Ok(())
}

/// The transaction's clock, the one every lifecycle date is taken from.
pub(super) async fn database_now(tx: &mut Tx<'_>) -> Result<DateTime<Utc>, TenancyError> {
    crate::auth::transaction::now(tx)
        .await
        .map_err(|_| TenancyError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("test timestamp")
            .with_timezone(&Utc)
    }

    fn latest(plan_id: &str, included_events: Option<i64>) -> LatestVersion {
        LatestVersion {
            version: 1,
            plan_id: plan_id.to_owned(),
            included_events,
        }
    }

    #[test]
    fn first_version_starts_this_hour_later_ones_keep_their_rules() {
        let now = at("2026-12-10T10:59:30Z");
        let this_hour = VersionStart {
            effective_from: at("2026-12-10T10:00:00Z"),
            limits_effective_at: now,
        };
        assert_eq!(version_start(None, Some(1_000_000), now), Some(this_hour));
        let trial = latest("trial", Some(100_000));
        assert_eq!(
            version_start(Some(&trial), Some(1_000_000), now),
            Some(upgrade_start(now))
        );
        let paid = latest("paid_1m", Some(1_000_000));
        assert_eq!(
            version_start(Some(&paid), Some(5_000_000), now),
            Some(upgrade_start(now))
        );
        assert_eq!(
            version_start(Some(&paid), Some(100_000), now),
            downgrade_start(now)
        );
    }
}
