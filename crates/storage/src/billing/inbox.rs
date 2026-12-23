//! `receiveBillingWebhook` storage (4-04 S6): the idempotent inbox and the
//! one transaction an event is applied in. The caller has verified the
//! signature; nothing here sees the body, only its SHA-256.
use super::apply;
use super::completion::{self, Verdict};
use crate::tenancy::{PgTenancy, TenancyError};
use metrilark_billing::adapter::ProviderSubscription;
use metrilark_billing::state::{Applied, StoredSubscription, from_provider};
use metrilark_billing::webhook::{EventId, EventKind, ProviderRef, WebhookEvent};
use uuid::Uuid;

/// What became of one signed event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Received {
    /// Already processed: 200 and nothing else.
    Replay,
    /// Applied, or nothing to apply (unknown type, unknown reference).
    Done,
    /// Older than the stored row: the provider's current state decides. The
    /// inbox row stays unprocessed until [`PgTenancy::apply_provider_state`].
    Stale {
        organization: Uuid,
        subscription_ref: ProviderRef,
    },
}

impl PgTenancy {
    /// Records the event and applies it in one transaction, locking the
    /// organization before its subscription, as `lifecycle_schedule` does.
    pub async fn receive_webhook(
        &self,
        provider: &str,
        event: &WebhookEvent,
        payload_hash: &[u8; 32],
    ) -> Result<Received, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        if !record(&mut tx, provider, &event.id, payload_hash).await? {
            tx.commit().await.map_err(TenancyError::db)?;
            return Ok(Received::Replay);
        }
        let Some(located) = apply::locate(&mut tx, provider, &event.kind).await? else {
            processed(&mut tx, provider, &event.id).await?;
            tx.commit().await.map_err(TenancyError::db)?;
            return Ok(Received::Done);
        };
        let stored = apply::lock(&mut tx, located.organization)
            .await?
            .map(|locked| locked.subscription);
        let verdict = completion::judge(
            &mut tx,
            provider,
            located.organization,
            stored.as_ref().map(|stored| &stored.row),
            &event.kind,
        )
        .await?;
        if verdict != Verdict::Apply {
            return record_only(tx, provider, &event.id, verdict).await;
        }
        apply::close_checkout(&mut tx, &located, &event.kind).await?;
        let outcome = metrilark_billing::state::apply(stored.as_ref(), event);
        let received = match outcome {
            Applied::Write(row) => {
                apply::write(
                    &mut tx,
                    provider,
                    located.organization,
                    stored.as_ref(),
                    &row,
                )
                .await?;
                if matches!(event.kind, EventKind::SubscriptionResumed { .. }) {
                    apply::resumed(&mut tx, located.organization).await?;
                }
                Received::Done
            }
            Applied::Stale => {
                let subscription_ref = stale_ref(&event.kind, stored.as_ref());
                tx.commit().await.map_err(TenancyError::db)?;
                return Ok(match subscription_ref {
                    Some(subscription_ref) => Received::Stale {
                        organization: located.organization,
                        subscription_ref,
                    },
                    None => Received::Done,
                });
            }
            Applied::Unchanged | Applied::Unmatched => Received::Done,
        };
        processed(&mut tx, provider, &event.id).await?;
        tx.commit().await.map_err(TenancyError::db)?;
        Ok(received)
    }

    /// Writes the provider's current state for a stale event and closes it.
    pub async fn apply_provider_state(
        &self,
        provider: &str,
        event: &EventId,
        organization: Uuid,
        snapshot: &ProviderSubscription,
    ) -> Result<(), TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let stored = apply::lock(&mut tx, organization)
            .await?
            .map(|locked| locked.subscription);
        // Checked again under this lock: the provider call ran between the
        // two transactions, and another organization may have bound the
        // reference, or this one a live subscription, meanwhile.
        let refusal = completion::snapshot_refusal(
            &mut tx,
            provider,
            organization,
            stored.as_ref().map(|stored| &stored.row),
            &snapshot.subscription_ref,
        )
        .await?;
        if let Some(refusal) = refusal {
            let refused = Verdict::Refused(refusal);
            return record_only(tx, provider, event, refused).await.map(|_| ());
        }
        let now = apply::database_now(&mut tx).await?;
        let row = from_provider(stored.as_ref().map(|stored| &stored.row), snapshot, now);
        apply::write(&mut tx, provider, organization, stored.as_ref(), &row).await?;
        processed(&mut tx, provider, event).await?;
        tx.commit().await.map_err(TenancyError::db)
    }
}

/// The subscription a stale event is about: its own reference, else the row's.
fn stale_ref(kind: &EventKind, stored: Option<&StoredSubscription>) -> Option<ProviderRef> {
    let own = match kind {
        EventKind::CheckoutCompleted {
            subscription_ref, ..
        }
        | EventKind::SubscriptionUpdated {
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
        } => Some(subscription_ref.clone()),
        _ => None,
    };
    own.or_else(|| stored.and_then(|stored| stored.row.provider_ref.clone()))
}

/// Marks the event processed without applying it: the checkout and the
/// subscription stay as they were, and the answer is 200, so the provider
/// does not retry. An already bound completion is a designed late webhook
/// (info); a refusal is a provider defect or a leaked signing key (warn).
async fn record_only(
    mut tx: crate::auth::transaction::Tx<'_>,
    provider: &str,
    event: &EventId,
    verdict: Verdict,
) -> Result<Received, TenancyError> {
    processed(&mut tx, provider, event).await?;
    tx.commit().await.map_err(TenancyError::db)?;
    match verdict {
        Verdict::Refused(refusal) => {
            tracing::warn!(target: "metrilark_storage::billing", code = refusal.code(), "signed provider event refused; recorded without effect");
        }
        Verdict::AlreadyBound => {
            tracing::info!(target: "metrilark_storage::billing", code = completion::ALREADY_BOUND_CODE, "checkout.completed for the subscription already bound; recorded without effect");
        }
        Verdict::Apply => {}
    }
    Ok(Received::Done)
}

/// Inserts the inbox row; false for an event already processed. A row left
/// unprocessed (a stale event whose provider read failed) is taken again.
async fn record(
    tx: &mut crate::auth::transaction::Tx<'_>,
    provider: &str,
    event: &EventId,
    payload_hash: &[u8; 32],
) -> Result<bool, TenancyError> {
    let inserted=sqlx::query!("/*cp:billing_inbox_insert*/ INSERT INTO public.webhook_inbox (provider,provider_event_id,payload_hash) VALUES ($1,$2,$3) ON CONFLICT (provider,provider_event_id) DO NOTHING RETURNING provider_event_id",provider,event.as_str(),payload_hash.as_slice()).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    if inserted.is_some() {
        return Ok(true);
    }
    let row=sqlx::query!("/*cp:billing_inbox_seen*/ SELECT processed_at FROM public.webhook_inbox WHERE provider=$1 AND provider_event_id=$2 FOR UPDATE",provider,event.as_str()).fetch_one(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(row.processed_at.is_none())
}

async fn processed(
    tx: &mut crate::auth::transaction::Tx<'_>,
    provider: &str,
    event: &EventId,
) -> Result<(), TenancyError> {
    sqlx::query!("/*cp:billing_inbox_processed*/ UPDATE public.webhook_inbox SET processed_at=now() WHERE provider=$1 AND provider_event_id=$2",provider,event.as_str()).execute(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(())
}
