//! `createCheckout` (4-04 S8): one transaction under `FOR UPDATE` of the
//! organization row, then of its subscription (the order of
//! `lifecycle_schedule` and the webhook). The provider is called inside it
//! (D-13): its own timeout bounds the lock, and the budget row of a call
//! commits whatever the provider answers, so two requests never both pass
//! the check, and a failed call still counts.
use super::mutation::{MutationError, ProviderHandle, call};
use super::read::CheckoutView;
use super::{idempotency, pause, rate};
use crate::auth::transaction::Tx;
use crate::tenancy::{PgTenancy, TenancyError, guard};
use chrono::{DateTime, Utc};
use metrilark_billing::adapter::CheckoutSession;
use metrilark_billing::catalog::{CatalogPlan, purchasable};
use metrilark_billing::checkout::{CheckoutFacts, CheckoutStep, decide};
use metrilark_billing::limits::{RateKind, checkout_expires_at};
use metrilark_billing::state::StoredState;
use metrilark_billing::webhook::ProviderRef;
use metrilark_control::authz::Rule;
use metrilark_identity::SessionDigest;
use uuid::Uuid;

/// `billing_idempotency.operation` of this request.
pub const OPERATION: &str = "createCheckout";
/// CHECK `checkout.url`.
const URL_MAX_BYTES: usize = 2048;

/// One `createCheckout` request after transport and schema checks.
#[derive(Debug, Clone, Copy)]
pub struct CheckoutRequest<'a> {
    pub plan_id: &'a str,
    pub idempotency_key: Uuid,
    /// SHA-256 of the request body (D-8).
    pub request_hash: [u8; 32],
    /// The id a new checkout gets; the provider sees it before the row.
    pub new_id: Uuid,
}

/// The organization's live `pending` checkout, as the transaction sees it.
struct LivePending {
    view: CheckoutView,
    provider: String,
    session_ref: Option<String>,
}

impl PgTenancy {
    /// The seven situations of the contract, in its order, after the
    /// organization's own expired `pending` is closed.
    pub async fn create_checkout(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        request: &CheckoutRequest<'_>,
        provider: Option<ProviderHandle<'_>>,
    ) -> Result<CheckoutView, MutationError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        guard::lifecycle_timeout(&mut tx).await?;
        guard::enter(&mut tx, digest, rule, organization, None).await?;
        let stored = lock_subscription(&mut tx, organization).await?;
        expire_stale(&mut tx, organization).await?;
        let outcome = match replay(&mut tx, organization, request).await? {
            Some(replayed) => replayed,
            None => situations(&mut tx, organization, request, stored, provider).await,
        };
        // Refusals commit too: the expiry above and a spent call stay.
        tx.commit().await.map_err(TenancyError::db)?;
        outcome
    }
}

async fn situations(
    tx: &mut Tx<'_>,
    organization: Uuid,
    request: &CheckoutRequest<'_>,
    stored: Option<StoredState>,
    provider: Option<ProviderHandle<'_>>,
) -> Result<CheckoutView, MutationError> {
    let now = super::apply::database_now(tx).await?;
    let paused = pause::billing_write(tx).await?;
    let plan = catalog_plan(tx, request.plan_id).await?;
    let live = live_pending(tx, organization).await?;
    let rate_limited = rate::exceeded(tx, organization, RateKind::Mutation, now).await?;
    let facts = CheckoutFacts {
        billing_write_paused: paused,
        requested_plan: request.plan_id,
        purchasable: purchasable(plan.as_ref()),
        live_pending_plan: live.as_ref().map(|live| live.view.plan_id.as_str()),
        stored,
        rate_limited,
    };
    match decide(&facts) {
        CheckoutStep::BillingRestoring => Err(MutationError::BillingRestoring),
        CheckoutStep::NotAllowed => Err(MutationError::NotAllowed),
        CheckoutStep::InvalidState => Err(MutationError::InvalidState),
        CheckoutStep::RateLimited(retry_after) => Err(MutationError::RateLimited {
            retry_after: retry_after.as_secs(),
        }),
        CheckoutStep::ReturnLivePending => {
            let live = live.ok_or(TenancyError::Unavailable)?;
            remember(tx, organization, request, live.view.id).await?;
            Ok(live.view)
        }
        CheckoutStep::ReplacePending | CheckoutStep::Create => {
            let provider = provider.ok_or(MutationError::ProviderUnavailable {
                reason: "not_configured",
            })?;
            // Counted before the call: a timeout or a refusal spends it too.
            rate::spend(tx, organization, RateKind::Mutation).await?;
            if let Some(old) = live {
                replace(tx, provider, &old).await?;
            }
            let view = open(tx, organization, request, provider, now).await?;
            remember(tx, organization, request, view.id).await?;
            Ok(view)
        }
    }
}

/// The same key again: the same body answers with what the first request
/// made, as it is now; another body is refused.
async fn replay(
    tx: &mut Tx<'_>,
    organization: Uuid,
    request: &CheckoutRequest<'_>,
) -> Result<Option<Result<CheckoutView, MutationError>>, MutationError> {
    let Some(recorded) = idempotency::find(tx, organization, request.idempotency_key).await? else {
        return Ok(None);
    };
    if recorded.operation != OPERATION || recorded.request_hash != request.request_hash {
        return Ok(Some(Err(MutationError::KeyReused)));
    }
    // The nightly cleanup removed the checkout: the request is new again.
    let Some(checkout) = recorded.checkout else {
        return Ok(None);
    };
    let row=sqlx::query!("/*cp:billing_checkout_replay*/ SELECT id,plan_id,state,url,error_code,created_at,expires_at,now() AS server_now FROM public.checkout WHERE id=$1 AND organization_id=$2",checkout,organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    let Some(row) = row else { return Ok(None) };
    Ok(Some(Ok(CheckoutView {
        id: row.id,
        plan_id: row.plan_id,
        state: row.state,
        url: row.url,
        error_code: row.error_code,
        created_at: row.created_at,
        expires_at: row.expires_at,
        server_now: row.server_now.ok_or(TenancyError::Unavailable)?,
    })))
}

async fn remember(
    tx: &mut Tx<'_>,
    organization: Uuid,
    request: &CheckoutRequest<'_>,
    checkout: Uuid,
) -> Result<(), TenancyError> {
    idempotency::record(
        tx,
        organization,
        request.idempotency_key,
        OPERATION,
        &request.request_hash,
        Some(checkout),
    )
    .await
}

async fn lock_subscription(
    tx: &mut Tx<'_>,
    organization: Uuid,
) -> Result<Option<StoredState>, TenancyError> {
    let row=sqlx::query!("/*cp:billing_checkout_lock_subscription*/ SELECT state FROM public.subscription WHERE organization_id=$1 FOR UPDATE",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    row.map(|row| StoredState::parse(&row.state).ok_or(TenancyError::Unavailable))
        .transpose()
}

/// The contract's one rule: `pending` and `expires_at ≤ now()` is `expired`.
/// `createCheckout` and the subscription timer close them; returns how many.
pub(super) async fn expire_stale(tx: &mut Tx<'_>, organization: Uuid) -> Result<u64, TenancyError> {
    let expired=sqlx::query!("/*cp:billing_checkout_expire_stale*/ UPDATE public.checkout SET state='expired',url=NULL,terminal_at=now() WHERE organization_id=$1 AND state='pending' AND expires_at<=now()",organization).execute(&mut **tx).await.map_err(TenancyError::db)?.rows_affected();
    Ok(expired)
}

pub(super) async fn catalog_plan(
    tx: &mut Tx<'_>,
    plan: &str,
) -> Result<Option<CatalogPlan>, TenancyError> {
    let row=sqlx::query!("/*cp:billing_checkout_plan*/ SELECT id,included_events,self_serve FROM public.plan WHERE id=$1",plan).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(row.map(|row| CatalogPlan {
        id: row.id,
        included_events: row.included_events,
        self_serve: row.self_serve,
    }))
}

async fn live_pending(
    tx: &mut Tx<'_>,
    organization: Uuid,
) -> Result<Option<LivePending>, TenancyError> {
    let row=sqlx::query!("/*cp:billing_checkout_live*/ SELECT id,plan_id,state,url,error_code,created_at,expires_at,provider,provider_session_ref,now() AS server_now FROM public.checkout WHERE organization_id=$1 AND state='pending' AND expires_at>now()",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    let Some(row) = row else { return Ok(None) };
    Ok(Some(LivePending {
        view: CheckoutView {
            id: row.id,
            plan_id: row.plan_id,
            state: row.state,
            url: row.url,
            error_code: row.error_code,
            created_at: row.created_at,
            expires_at: row.expires_at,
            server_now: row.server_now.ok_or(TenancyError::Unavailable)?,
        },
        provider: row.provider,
        session_ref: row.provider_session_ref,
    }))
}

/// Situation 6: the provider closes the old session first, so a payment on
/// it cannot follow the new one; only then the row becomes `expired`.
async fn replace(
    tx: &mut Tx<'_>,
    provider: ProviderHandle<'_>,
    old: &LivePending,
) -> Result<(), MutationError> {
    if let Some(raw) = &old.session_ref {
        // A session of another provider cannot be closed from here.
        if old.provider != provider.name {
            return Err(MutationError::ProviderUnavailable {
                reason: "other_provider",
            });
        }
        let session = ProviderRef::try_from(raw.clone()).map_err(|_| TenancyError::Unavailable)?;
        call(provider.adapter.revoke_checkout(&session)).await?;
    }
    sqlx::query!("/*cp:billing_checkout_replace*/ UPDATE public.checkout SET state='expired',url=NULL,terminal_at=now() WHERE id=$1 AND state='pending'",old.view.id).execute(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(())
}

/// Situations 6 and 7: a provider session, then its row.
async fn open(
    tx: &mut Tx<'_>,
    organization: Uuid,
    request: &CheckoutRequest<'_>,
    provider: ProviderHandle<'_>,
    now: DateTime<Utc>,
) -> Result<CheckoutView, MutationError> {
    let session = call(
        provider
            .adapter
            .create_checkout(request.new_id, request.plan_id),
    )
    .await?;
    let expires_at = checkout_expires_at(now, session.expires_at);
    if !acceptable(&session, now, expires_at) {
        return Err(MutationError::ProviderUnavailable {
            reason: "invalid_response",
        });
    }
    sqlx::query!("/*cp:billing_checkout_insert*/ INSERT INTO public.checkout (id,organization_id,plan_id,provider,provider_session_ref,url,created_at,expires_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",request.new_id,organization,request.plan_id,provider.name,session.session_ref.as_str(),session.url,now,expires_at).execute(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(CheckoutView {
        id: request.new_id,
        plan_id: request.plan_id.to_owned(),
        state: "pending".to_owned(),
        url: Some(session.url),
        error_code: None,
        created_at: now,
        expires_at,
        server_now: now,
    })
}

/// A session the row's CHECKs accept: still open, a URL that fits.
fn acceptable(session: &CheckoutSession, now: DateTime<Utc>, expires_at: DateTime<Utc>) -> bool {
    expires_at > now && !session.url.is_empty() && session.url.len() <= URL_MAX_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;

    fn session(url: &str) -> CheckoutSession {
        CheckoutSession {
            session_ref: ProviderRef::try_from("fcs_1".to_owned()).expect("ref"),
            url: url.to_owned(),
            expires_at: None,
        }
    }

    #[test]
    fn a_session_must_fit_the_row() {
        let now = Utc::now();
        let later = now + TimeDelta::hours(1);
        assert!(acceptable(&session("https://p.test/c/1"), now, later));
        assert!(!acceptable(&session(""), now, later));
        assert!(!acceptable(&session(&"x".repeat(2049)), now, later));
        assert!(!acceptable(&session("https://p.test/c/1"), now, now));
    }
}
