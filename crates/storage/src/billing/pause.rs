//! "Billing read-only" (ADR-0008 п. 14 шаг 10): while a restore has not
//! reconciled with the provider, payment mutations answer 503
//! `billing_restoring`; reads keep working.
use crate::auth::transaction::Tx;
use crate::tenancy::TenancyError;

/// Whether a `maintenance_pause` row with `job = billing_write` exists.
pub(super) async fn billing_write(tx: &mut Tx<'_>) -> Result<bool, TenancyError> {
    let rows = sqlx::query!(
        "/*cp:billing_write_pause*/ SELECT job FROM public.maintenance_pause WHERE job IN ('billing_write')"
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(TenancyError::db)?;
    Ok(!rows.is_empty())
}
