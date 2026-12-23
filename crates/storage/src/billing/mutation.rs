//! What the payment mutations (`createCheckout`, `changePlan`) and the plan
//! change preview share: the provider they call, one bounded provider call
//! and the refusals they answer with.
use crate::tenancy::TenancyError;
use metrilark_billing::adapter::{AdapterError, ProviderAdapter};
use metrilark_billing::limits::PROVIDER_TIMEOUT;
use std::future::Future;
use thiserror::Error;

/// The configured provider a call goes to.
#[derive(Debug, Clone, Copy)]
pub struct ProviderHandle<'a> {
    pub name: &'a str,
    pub adapter: &'a dyn ProviderAdapter,
}

/// Why a billing operation is refused. `ProviderUnavailable` names its cause
/// for the log only: the answer is one 503 `temporarily_unavailable`.
#[derive(Debug, Error)]
pub enum MutationError {
    #[error(transparent)]
    Tenancy(#[from] TenancyError),
    #[error("billing_restoring")]
    BillingRestoring,
    #[error("plan_not_allowed")]
    NotAllowed,
    #[error("idempotency_key_reused")]
    KeyReused,
    #[error("invalid_state")]
    InvalidState,
    #[error("rate_limited")]
    RateLimited { retry_after: u64 },
    #[error("payment provider unavailable: {reason}")]
    ProviderUnavailable { reason: &'static str },
}

/// One provider call within [`PROVIDER_TIMEOUT`] (D-13).
pub(super) async fn call<T>(
    future: impl Future<Output = Result<T, AdapterError>>,
) -> Result<T, MutationError> {
    match tokio::time::timeout(PROVIDER_TIMEOUT, future).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(MutationError::ProviderUnavailable {
            reason: adapter_reason(error),
        }),
        Err(_) => Err(MutationError::ProviderUnavailable { reason: "timeout" }),
    }
}

fn adapter_reason(error: AdapterError) -> &'static str {
    match error {
        AdapterError::Unavailable => "unavailable",
        AdapterError::Refused => "refused",
        AdapterError::InvalidResponse => "invalid_response",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn adapter_failures_are_one_unavailable() {
        for (error, reason) in [
            (AdapterError::Unavailable, "unavailable"),
            (AdapterError::Refused, "refused"),
            (AdapterError::InvalidResponse, "invalid_response"),
        ] {
            let outcome = call(async move { Err::<(), _>(error) }).await;
            assert!(
                matches!(outcome, Err(MutationError::ProviderUnavailable { reason: r }) if r == reason)
            );
        }
    }
}
