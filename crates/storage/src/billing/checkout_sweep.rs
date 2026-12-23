//! Checkouts whose `checkout.*` webhook never came (4-04, S12 decision):
//! after the subscription pass, the reconciliation asks the provider about
//! every `pending` checkout older than [`CHECKOUT_FETCH_AFTER`] and every
//! checkout our expiry timer closed since `since` (a payment can land after
//! it). A terminal answer is written as the webhook writes it: the same
//! checkout close, then the same subscription rule and row write, so a late
//! webhook finds the checkout closed and the row newer and changes nothing.
//!
//! As for subscriptions, nothing is written unless every read answered; an
//! unanswered read is a warning, the checkouts stay for the next pass (or
//! their webhook, or the expiry timer), and the pass's ending is not
//! changed: restore step 10 reads it for subscriptions only.
use super::apply::{self, Located};
use super::completion::{self, Verdict};
use super::mutation::ProviderHandle;
use super::reconcile::ReconcileCounts;
use crate::auth::transaction::Tx;
use crate::quota_notices::bounded;
use crate::tenancy::TenancyError;
use chrono::{DateTime, Utc};
use metrilark_billing::limits::PROVIDER_TIMEOUT;
use metrilark_billing::reconcile::{CHECKOUT_FETCH_AFTER, FetchFailure, fetch_failure};
use metrilark_billing::state::{Applied, apply as apply_event};
use metrilark_billing::webhook::{EventId, EventKind, ProviderRef, WebhookEvent};
use sqlx::Connection;
use std::collections::HashSet;
use uuid::Uuid;

/// A checkout to ask about.
struct Queued {
    checkout: Uuid,
    organization: Uuid,
    provider: String,
    session: ProviderRef,
}

/// A terminal answer, as the event its webhook would have carried.
struct Answer {
    queued: Queued,
    kind: EventKind,
}

/// Reads every queued checkout, then writes the terminal ones in one
/// transaction; `counts.checkouts` is how many it closed. `Err` only for
/// the database.
pub(super) async fn sweep<C: Connection<Database = sqlx::Postgres>>(
    connection: &mut C,
    providers: &[ProviderHandle<'_>],
    since: DateTime<Utc>,
    scope: Option<&HashSet<Uuid>>,
    counts: &mut ReconcileCounts,
) -> Result<(), TenancyError> {
    let queued = queue(connection, since, scope).await?;
    let Some(answers) = fetch(providers, queued).await else {
        return Ok(());
    };
    let written = write(connection, answers).await?;
    counts.checkouts = written;
    Ok(())
}

async fn queue<C: Connection<Database = sqlx::Postgres>>(
    connection: &mut C,
    since: DateTime<Utc>,
    scope: Option<&HashSet<Uuid>>,
) -> Result<Vec<Queued>, TenancyError> {
    let mut tx = connection.begin().await.map_err(TenancyError::db)?;
    bounded(&mut tx).await?;
    let now = crate::auth::transaction::now(&mut tx).await?;
    let older = now - CHECKOUT_FETCH_AFTER;
    let rows=sqlx::query!("/*cp:billing_reconcile_checkouts*/ SELECT id,organization_id,provider,provider_session_ref FROM public.checkout WHERE provider_session_ref IS NOT NULL AND ((state='pending' AND created_at<=$1) OR (state='expired' AND terminal_at>=$2)) ORDER BY organization_id",older,since).fetch_all(&mut *tx).await.map_err(TenancyError::db)?;
    tx.commit().await.map_err(TenancyError::db)?;
    Ok(rows
        .into_iter()
        .filter(|row| scope.is_none_or(|scope| scope.contains(&row.organization_id)))
        .filter_map(|row| {
            let session = ProviderRef::try_from(row.provider_session_ref?).ok()?;
            Some(Queued {
                checkout: row.id,
                organization: row.organization_id,
                provider: row.provider,
                session,
            })
        })
        .collect())
}

/// Every provider read; `None` as soon as one goes unanswered.
async fn fetch(providers: &[ProviderHandle<'_>], queued: Vec<Queued>) -> Option<Vec<Answer>> {
    let mut answers = Vec::new();
    for item in queued {
        let Some(provider) = providers.iter().find(|p| p.name == item.provider) else {
            continue;
        };
        let answer = tokio::time::timeout(
            PROVIDER_TIMEOUT,
            provider.adapter.fetch_checkout(&item.session),
        )
        .await;
        let failure = match answer {
            Ok(Ok(checkout)) => {
                if let Some(kind) = checkout.event(item.session.clone()) {
                    answers.push(Answer { queued: item, kind });
                }
                continue;
            }
            Ok(Err(error)) => fetch_failure(Some(error)),
            Err(_) => fetch_failure(None),
        };
        // A session the provider does not know stays for its expiry timer.
        match failure {
            FetchFailure::Missing => {}
            FetchFailure::Unavailable => {
                tracing::warn!(target: "metrilark_storage::billing", code = "billing_reconcile_checkout_unavailable", "provider did not answer about a checkout; no checkout was written");
                return None;
            }
        }
    }
    Some(answers)
}

/// One transaction, organization by organization in id order; returns how
/// many checkouts it closed.
async fn write<C: Connection<Database = sqlx::Postgres>>(
    connection: &mut C,
    answers: Vec<Answer>,
) -> Result<u64, TenancyError> {
    let mut tx = connection.begin().await.map_err(TenancyError::db)?;
    bounded(&mut tx).await?;
    let now = apply::database_now(&mut tx).await?;
    let mut closed = 0;
    for answer in answers {
        if settle(&mut tx, answer, now).await? {
            closed += 1;
        }
    }
    tx.commit().await.map_err(TenancyError::db)?;
    Ok(closed)
}

/// The webhook's own steps, in its lock order. A checkout already closed
/// (its webhook came meanwhile) is left with everything it wrote.
async fn settle(tx: &mut Tx<'_>, answer: Answer, now: DateTime<Utc>) -> Result<bool, TenancyError> {
    let Answer { queued, kind } = answer;
    let stored = apply::lock(tx, queued.organization)
        .await?
        .map(|locked| locked.subscription);
    let located = Located {
        organization: queued.organization,
        checkout: Some(queued.checkout),
    };
    let verdict = completion::judge(
        tx,
        &queued.provider,
        queued.organization,
        stored.as_ref().map(|stored| &stored.row),
        &kind,
    )
    .await?;
    match verdict {
        Verdict::Apply => {}
        // The provider says this checkout was paid and the live subscription
        // is exactly the one it bought: the checkout's true end is
        // `completed`, and left open it would be asked about on every pass.
        // The row already says what the payment means, so nothing is written.
        Verdict::AlreadyBound => return apply::close_checkout(tx, &located, &kind).await,
        // A misbehaving provider: no write, and the checkout stays as it is
        // for the operator (a pending one is logged again each pass, an
        // expired one until it leaves the `since` window).
        Verdict::Refused(refusal) => {
            tracing::warn!(target: "metrilark_storage::billing", code = refusal.reconcile_code(), "provider answered a checkout with a subscription that cannot be bound; no checkout was written");
            return Ok(false);
        }
    }
    if !apply::close_checkout(tx, &located, &kind).await? {
        return Ok(false);
    }
    // Never recorded in the inbox: the id only satisfies the event's shape.
    let id = EventId::try_from(format!("reconcile_{}", queued.checkout.simple()))
        .map_err(|_| TenancyError::Unavailable)?;
    let event = WebhookEvent {
        id,
        created: now,
        kind,
    };
    if let Applied::Write(row) = apply_event(stored.as_ref(), &event) {
        apply::write(
            tx,
            &queued.provider,
            queued.organization,
            stored.as_ref(),
            &row,
        )
        .await?;
    }
    Ok(true)
}
