//! `billing_rate`: one row per request that reached the provider, a failed
//! one too (OpenAPI `RateLimited`, data-model `billing_rate`). Counting and
//! inserting happen in the caller's transaction under the organization lock,
//! so every API instance sees one counter and a restart does not empty it.
use crate::auth::transaction::Tx;
use crate::tenancy::TenancyError;
use chrono::{DateTime, Utc};
use metrilark_billing::limits::{RATE_WINDOW, RateKind, rate_exceeded};
use std::time::Duration;
use uuid::Uuid;

/// `Retry-After` of the 429 when the organization's budget of `kind` is
/// spent at `now`, the transaction clock.
pub(super) async fn exceeded(
    tx: &mut Tx<'_>,
    organization: Uuid,
    kind: RateKind,
    now: DateTime<Utc>,
) -> Result<Option<Duration>, TenancyError> {
    let since = now - RATE_WINDOW;
    let budget = i64::from(kind.per_hour());
    let newest_first: Vec<DateTime<Utc>> = sqlx::query!(
        "/*cp:billing_rate_recent*/ SELECT created_at FROM public.billing_rate WHERE organization_id=$1 AND kind=$2 AND created_at>$3 ORDER BY created_at DESC LIMIT $4",
        organization,
        kind.as_str(),
        since,
        budget
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(TenancyError::db)?
    .into_iter()
    .map(|row| row.created_at)
    .collect();
    Ok(rate_exceeded(kind, &newest_first, now))
}

/// Spends one call of `kind`; written before the provider is called and
/// committed whatever the provider answers.
pub(super) async fn spend(
    tx: &mut Tx<'_>,
    organization: Uuid,
    kind: RateKind,
) -> Result<(), TenancyError> {
    sqlx::query!(
        "/*cp:billing_rate_insert*/ INSERT INTO public.billing_rate (organization_id,kind) VALUES ($1,$2)",
        organization,
        kind.as_str()
    )
    .execute(&mut **tx)
    .await
    .map_err(TenancyError::db)?;
    Ok(())
}
