//! `Idempotency-Key` of payment mutations (D-8): the key keeps the SHA-256
//! of the request, not a response snapshot. A replay answers with the
//! current state of what the first request made, so a URL never outlives its
//! `pending` checkout here (S-15).
use crate::auth::transaction::Tx;
use crate::tenancy::TenancyError;
use uuid::Uuid;

/// What a key was first used for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Recorded {
    pub operation: String,
    pub request_hash: Vec<u8>,
    /// `createCheckout` only; NULL once the nightly cleanup removed the row.
    pub checkout: Option<Uuid>,
}

pub(super) async fn find(
    tx: &mut Tx<'_>,
    organization: Uuid,
    key: Uuid,
) -> Result<Option<Recorded>, TenancyError> {
    let row=sqlx::query!("/*cp:billing_idempotency_find*/ SELECT operation,request_hash,checkout_id FROM public.billing_idempotency WHERE organization_id=$1 AND key=$2",organization,key).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(row.map(|row| Recorded {
        operation: row.operation,
        request_hash: row.request_hash,
        checkout: row.checkout_id,
    }))
}

/// Keeps the key of a request that succeeded. Under the organization lock a
/// second writer of the same key cannot exist; a row the cleanup has not yet
/// removed stays as it is.
pub(super) async fn record(
    tx: &mut Tx<'_>,
    organization: Uuid,
    key: Uuid,
    operation: &str,
    request_hash: &[u8; 32],
    checkout: Option<Uuid>,
) -> Result<(), TenancyError> {
    sqlx::query!("/*cp:billing_idempotency_insert*/ INSERT INTO public.billing_idempotency (organization_id,key,operation,request_hash,checkout_id) VALUES ($1,$2,$3,$4,$5) ON CONFLICT (organization_id,key) DO NOTHING",organization,key,operation,request_hash.as_slice(),checkout).execute(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(())
}
