//! `changePlan` and `previewPlanChange` (4-04 S9): one transaction under
//! `FOR UPDATE` of the organization row, then of its subscription (the lock
//! order of `createCheckout` and the webhook). The provider is called inside
//! it with its own timeout (D-13), so the budget check and the budget row
//! cannot be passed by two requests at once.
//!
//! The plan itself changes only when the provider confirms it (D-14): an
//! upgrade, cancel and resume write nothing here. A downgrade and dropping a
//! scheduled one are the provider's schedule, mirrored at once with the
//! webhook's own row write: the `scheduled_plan_id` the screen shows and the
//! future plan version that admission reads (data-model `plan_version`,
//! находка gate m-32). Every statement here is one the webhook, the reads or
//! `createCheckout` already run.
use super::apply::{self, database_now, insert_version};
use super::checkout::catalog_plan;
use super::mutation::{MutationError, ProviderHandle, call};
use super::read::{Price, plan_price};
use super::{idempotency, pause, rate};
use crate::auth::transaction::Tx;
use crate::tenancy::guard::{self, Guard};
use crate::tenancy::{PgTenancy, TenancyError};
use chrono::{DateTime, Utc};
use metrilark_billing::catalog::CatalogPlan;
use metrilark_billing::dates::downgrade_start;
use metrilark_billing::limits::RateKind;
use metrilark_billing::plan_change::{
    ChangeKind, ChangeRefused, ChangeTarget, CurrentSubscription, PlanChange, ProviderCall,
    classify, provider_call,
};
use metrilark_billing::preview::{Preview, preview};
use metrilark_billing::state::{StoredSubscription, SubscriptionRow};
use metrilark_billing::webhook::ProviderRef;
use metrilark_control::authz::Rule;
use metrilark_identity::SessionDigest;
use uuid::Uuid;

/// `billing_idempotency.operation` of this request.
pub const OPERATION: &str = "changePlan";

/// One `changePlan` request after transport and schema checks.
#[derive(Debug, Clone, Copy)]
pub struct ChangeRequest<'a> {
    pub plan_id: &'a str,
    pub idempotency_key: Uuid,
    /// SHA-256 of the request body (D-8).
    pub request_hash: [u8; 32],
}

/// A preview with the price of the plan it moves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanChangePreview {
    pub preview: Preview,
    pub price: Option<Price>,
}

/// The stored subscription row, locked, with its provider and its plan's
/// catalog row.
struct Stored {
    subscription: StoredSubscription,
    provider: Option<String>,
    plan: CatalogPlan,
}

impl Stored {
    fn current(&self) -> CurrentSubscription<'_> {
        let row = &self.subscription.row;
        CurrentSubscription {
            state: row.state,
            plan: &self.plan,
            cancel_at_period_end: row.cancel_at_period_end,
            current_period_end: row.current_period_end,
            scheduled_plan_id: row.scheduled_plan_id.as_deref(),
        }
    }

    /// The provider subscription behind the row and the provider to ask
    /// about it; none in a build without providers (D-11), nor when the row
    /// belongs to another provider: its reference means nothing to this one.
    fn reference<'p>(
        &self,
        provider: Option<ProviderHandle<'p>>,
    ) -> Result<(ProviderRef, ProviderHandle<'p>), MutationError> {
        let provider = provider.ok_or(MutationError::ProviderUnavailable {
            reason: "not_configured",
        })?;
        if self.provider.as_deref() != Some(provider.name) {
            return Err(MutationError::ProviderUnavailable {
                reason: "provider_mismatch",
            });
        }
        let reference = self.subscription.row.provider_ref.clone().ok_or(
            MutationError::ProviderUnavailable {
                reason: "no_reference",
            },
        )?;
        Ok((reference, provider))
    }
}

/// What a classified request is about, read under the locks.
struct Classified {
    stored: Option<Stored>,
    target: ChangeTarget,
    change: PlanChange,
}

impl PgTenancy {
    /// `changePlan`. `Ok` means 202: the caller answers with the subscription
    /// as it reads after this commit.
    pub async fn change_plan(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        request: &ChangeRequest<'_>,
        provider: Option<ProviderHandle<'_>>,
    ) -> Result<(), MutationError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        guard::lifecycle_timeout(&mut tx).await?;
        let guard = guard::enter(&mut tx, digest, rule, organization, None).await?;
        let stored = lock_subscription(&mut tx, organization).await?;
        let outcome = match replay(&mut tx, organization, request).await? {
            Some(replayed) => replayed,
            None => {
                change(
                    &mut tx,
                    &guard,
                    rule,
                    organization,
                    request,
                    stored,
                    provider,
                )
                .await
            }
        };
        // Refusals commit too: a spent provider call stays spent.
        tx.commit().await.map_err(TenancyError::db)?;
        outcome
    }

    /// `previewPlanChange`: the refusals of `changePlan` for the same
    /// `plan_id` without step-up and the read-only mode; the provider is
    /// asked for the subscription, so a preview needs it up.
    pub async fn preview_plan_change(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        plan_id: &str,
        provider: Option<ProviderHandle<'_>>,
    ) -> Result<PlanChangePreview, MutationError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        guard::lifecycle_timeout(&mut tx).await?;
        guard::enter(&mut tx, digest, rule, organization, None).await?;
        let stored = lock_subscription(&mut tx, organization).await?;
        let outcome = preview_change(&mut tx, organization, plan_id, stored, provider).await;
        tx.commit().await.map_err(TenancyError::db)?;
        outcome
    }
}

async fn change(
    tx: &mut Tx<'_>,
    guard: &Guard,
    rule: &Rule,
    organization: Uuid,
    request: &ChangeRequest<'_>,
    stored: Option<Stored>,
    provider: Option<ProviderHandle<'_>>,
) -> Result<(), MutationError> {
    if pause::billing_write(tx).await? {
        return Err(MutationError::BillingRestoring);
    }
    let now = database_now(tx).await?;
    let Classified {
        stored,
        target,
        change,
    } = classified(tx, request.plan_id, stored, now).await?;
    // Asked after the state checks: a refused change needs no step-up.
    guard.step_up(rule.needs_plan_step_up(change.kind.needs_step_up()))?;
    // A repeat of what the provider already has: no call, no budget.
    if change.calls_provider {
        let stored = stored.as_ref().ok_or(MutationError::InvalidState)?;
        let accepted_by = ask_provider(
            tx,
            organization,
            stored,
            &target,
            change.kind,
            provider,
            now,
        )
        .await?;
        mirror_schedule(
            tx,
            organization,
            accepted_by,
            stored,
            &target,
            change.kind,
            now,
        )
        .await?;
    }
    remember(tx, organization, request).await?;
    Ok(())
}

/// Asks the provider; returns the name of the provider that accepted.
async fn ask_provider<'p>(
    tx: &mut Tx<'_>,
    organization: Uuid,
    stored: &Stored,
    target: &ChangeTarget,
    kind: ChangeKind,
    provider: Option<ProviderHandle<'p>>,
    now: DateTime<Utc>,
) -> Result<&'p str, MutationError> {
    if let Some(retry_after) = rate::exceeded(tx, organization, RateKind::Mutation, now).await? {
        return Err(MutationError::RateLimited {
            retry_after: retry_after.as_secs(),
        });
    }
    let (subscription, provider) = stored.reference(provider)?;
    let adapter = provider.adapter;
    let request =
        provider_call(kind, target, &stored.plan.id, now).ok_or(TenancyError::Unavailable)?;
    // Counted before the call: a timeout or a refusal spends it too.
    rate::spend(tx, organization, RateKind::Mutation).await?;
    match request {
        ProviderCall::ChangePlan { plan_id, timing } => {
            call(adapter.change_plan(&subscription, &plan_id, timing)).await?;
        }
        ProviderCall::CancelAtPeriodEnd => {
            call(adapter.cancel_at_period_end(&subscription)).await?
        }
        ProviderCall::Resume => call(adapter.resume(&subscription)).await?,
    }
    Ok(provider.name)
}

/// The schedule the provider accepted, written as the webhook writes a row:
/// a downgrade starts its future version with the next window; dropping one
/// writes the current plan over it (`state::version_writes`).
async fn mirror_schedule(
    tx: &mut Tx<'_>,
    organization: Uuid,
    provider: &str,
    stored: &Stored,
    target: &ChangeTarget,
    kind: ChangeKind,
    now: DateTime<Utc>,
) -> Result<(), TenancyError> {
    let scheduled = match (kind, target) {
        (ChangeKind::Downgrade, ChangeTarget::Plan(plan_id)) => Some(plan_id.clone()),
        (ChangeKind::CancelScheduledDowngrade, _) => None,
        _ => return Ok(()),
    };
    let row = SubscriptionRow {
        scheduled_plan_id: scheduled.clone(),
        ..stored.subscription.row.clone()
    };
    apply::write(tx, provider, organization, Some(&stored.subscription), &row).await?;
    if let Some(plan_id) = scheduled {
        let start = downgrade_start(now).ok_or(TenancyError::Unavailable)?;
        insert_version(tx, organization, &plan_id, start).await?;
    }
    Ok(())
}

async fn preview_change(
    tx: &mut Tx<'_>,
    organization: Uuid,
    plan_id: &str,
    stored: Option<Stored>,
    provider: Option<ProviderHandle<'_>>,
) -> Result<PlanChangePreview, MutationError> {
    let now = database_now(tx).await?;
    let Classified {
        stored,
        target,
        change,
    } = classified(tx, plan_id, stored, now).await?;
    let stored = stored.ok_or(MutationError::InvalidState)?;
    if let Some(retry_after) = rate::exceeded(tx, organization, RateKind::Preview, now).await? {
        return Err(MutationError::RateLimited {
            retry_after: retry_after.as_secs(),
        });
    }
    let (subscription, provider) = stored.reference(provider)?;
    rate::spend(tx, organization, RateKind::Preview).await?;
    let snapshot = call(provider.adapter.fetch_subscription(&subscription)).await?;
    // A cancel ends with the provider's period, not the quota window.
    let period_end = snapshot
        .current_period_end
        .or(stored.subscription.row.current_period_end);
    let preview = preview(change.kind, now, period_end).ok_or(TenancyError::Unavailable)?;
    let price = match (change.kind, &target) {
        (ChangeKind::Upgrade | ChangeKind::Downgrade, ChangeTarget::Plan(plan_id)) => {
            plan_price(tx, plan_id).await?
        }
        _ => None,
    };
    Ok(PlanChangePreview { preview, price })
}

/// The situation of `plan_id` from the stored subscription: 422 for a plan
/// that cannot be bought, 409 for a change the state does not allow.
async fn classified(
    tx: &mut Tx<'_>,
    plan_id: &str,
    stored: Option<Stored>,
    now: DateTime<Utc>,
) -> Result<Classified, MutationError> {
    let target = ChangeTarget::parse(plan_id);
    let target_plan = match &target {
        ChangeTarget::Plan(id) => catalog_plan(tx, id).await?,
        ChangeTarget::Cancel | ChangeTarget::Resume => None,
    };
    let current = stored.as_ref().map(Stored::current);
    let change =
        classify(current.as_ref(), &target, target_plan.as_ref(), now).map_err(|refused| {
            match refused {
                ChangeRefused::InvalidState => MutationError::InvalidState,
                ChangeRefused::NotAllowed(_) => MutationError::NotAllowed,
            }
        })?;
    Ok(Classified {
        stored,
        target,
        change,
    })
}

/// The same key again: the same body answers with the subscription as it is
/// now, another body (or another operation's key) is refused.
async fn replay(
    tx: &mut Tx<'_>,
    organization: Uuid,
    request: &ChangeRequest<'_>,
) -> Result<Option<Result<(), MutationError>>, MutationError> {
    let Some(recorded) = idempotency::find(tx, organization, request.idempotency_key).await? else {
        return Ok(None);
    };
    if recorded.operation != OPERATION || recorded.request_hash != request.request_hash {
        return Ok(Some(Err(MutationError::KeyReused)));
    }
    Ok(Some(Ok(())))
}

async fn remember(
    tx: &mut Tx<'_>,
    organization: Uuid,
    request: &ChangeRequest<'_>,
) -> Result<(), TenancyError> {
    idempotency::record(
        tx,
        organization,
        request.idempotency_key,
        OPERATION,
        &request.request_hash,
        None,
    )
    .await
}

/// Locks the organization, then its subscription (`apply::lock`).
async fn lock_subscription(
    tx: &mut Tx<'_>,
    organization: Uuid,
) -> Result<Option<Stored>, TenancyError> {
    let Some(apply::Locked {
        subscription,
        provider,
    }) = apply::lock(tx, organization).await?
    else {
        return Ok(None);
    };
    let plan = catalog_plan(tx, &subscription.row.plan_id)
        .await?
        .ok_or(TenancyError::Unavailable)?;
    Ok(Some(Stored {
        subscription,
        provider,
        plan,
    }))
}
