//! The one entry point to a payment provider (4-04). Only `fake` implements
//! it (S5, behind `fake-providers`); a real provider is outside the ticket
//! (O-5). The trait is object safe: the API keeps `Arc<dyn ProviderAdapter>`
//! per configured provider. Calls return boxed futures, as
//! `metrilark_core::health::Probe` does.

use crate::webhook::{CheckoutError, EventKind, ProviderRef, ProviderState, WebhookEvent};
use chrono::{DateTime, Utc};
use std::future::Future;
use std::pin::Pin;
use thiserror::Error;
use uuid::Uuid;

pub type AdapterFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, AdapterError>> + Send + 'a>>;

/// How a provider call failed. Carries no provider body (no personal data).
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum AdapterError {
    /// Timeout, refused connection or a provider-side failure: 503
    /// `temporarily_unavailable`, the call still counts against the limit.
    #[error("payment provider unavailable")]
    Unavailable,
    /// The provider answered and declined the call.
    #[error("payment provider refused the call")]
    Refused,
    /// The provider answered with something the adapter cannot read.
    #[error("payment provider answer unreadable")]
    InvalidResponse,
}

/// Why a webhook is not accepted.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum WebhookRejected {
    /// No or unreadable signature header, wrong signature, or a signature
    /// time outside ±5 min: one and the same 401 `unauthorized`.
    #[error("webhook signature rejected")]
    Unauthorized,
    /// Correctly signed, but not an event: 400.
    #[error("webhook body is not a provider event: {0}")]
    Malformed(&'static str),
}

/// A provider checkout session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutSession {
    pub session_ref: ProviderRef,
    /// The provider page; stored only while the checkout is `pending`.
    pub url: String,
    /// End of the provider session, if it has one; see
    /// [`crate::limits::checkout_expires_at`].
    pub expires_at: Option<DateTime<Utc>>,
}

/// When a plan change takes effect at the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeTiming {
    /// Upgrade, or a change back to the current plan that drops a
    /// scheduled downgrade.
    Now,
    /// Downgrade: from the start of the next quota window.
    At(DateTime<Utc>),
}

/// The provider's own view of a subscription (reconciliation, stale events).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSubscription {
    pub subscription_ref: ProviderRef,
    pub state: ProviderState,
    pub plan_id: String,
    pub current_period_end: Option<DateTime<Utc>>,
    pub cancel_at_period_end: bool,
    pub canceled_at: Option<DateTime<Utc>>,
    pub scheduled_plan_id: Option<String>,
}

/// The provider's own view of a checkout session, for a `checkout.*`
/// webhook that never arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderCheckout {
    /// Still open at the provider: nothing to write yet.
    Open,
    Completed {
        subscription_ref: ProviderRef,
        plan_id: String,
        current_period_end: DateTime<Utc>,
    },
    Failed {
        error_code: CheckoutError,
    },
    Expired,
}

impl ProviderCheckout {
    /// The event the lost webhook would have carried; `None` while open.
    /// The answer is applied by the webhook's own path, so both end alike.
    pub fn event(self, checkout_ref: ProviderRef) -> Option<EventKind> {
        match self {
            Self::Open => None,
            Self::Completed {
                subscription_ref,
                plan_id,
                current_period_end,
            } => Some(EventKind::CheckoutCompleted {
                checkout_ref,
                subscription_ref,
                plan_id,
                current_period_end,
            }),
            Self::Failed { error_code } => Some(EventKind::CheckoutFailed {
                checkout_ref,
                error_code,
            }),
            Self::Expired => Some(EventKind::CheckoutExpired { checkout_ref }),
        }
    }
}

pub trait ProviderAdapter: std::fmt::Debug + Send + Sync {
    /// A new checkout session for `plan_id`; `checkout_id` is ours and lets
    /// the provider make a retried call idempotent.
    fn create_checkout<'a>(
        &'a self,
        checkout_id: Uuid,
        plan_id: &'a str,
    ) -> AdapterFuture<'a, CheckoutSession>;

    /// Closes a session replaced by a checkout for another plan.
    fn revoke_checkout<'a>(&'a self, session_ref: &'a ProviderRef) -> AdapterFuture<'a, ()>;

    fn change_plan<'a>(
        &'a self,
        subscription_ref: &'a ProviderRef,
        plan_id: &'a str,
        timing: ChangeTiming,
    ) -> AdapterFuture<'a, ()>;

    fn cancel_at_period_end<'a>(
        &'a self,
        subscription_ref: &'a ProviderRef,
    ) -> AdapterFuture<'a, ()>;

    /// Immediate cancellation (deletion fence, ADR-0007 п. 6).
    fn cancel_now<'a>(&'a self, subscription_ref: &'a ProviderRef) -> AdapterFuture<'a, ()>;

    /// Drops `cancel_at_period_end` before the period ends.
    fn resume<'a>(&'a self, subscription_ref: &'a ProviderRef) -> AdapterFuture<'a, ()>;

    fn fetch_subscription<'a>(
        &'a self,
        subscription_ref: &'a ProviderRef,
    ) -> AdapterFuture<'a, ProviderSubscription>;

    /// Where a checkout session ended (reconciliation of a lost webhook).
    /// A provider that cannot say answers `Unavailable`, and the checkout
    /// waits for its webhook or its expiry timer.
    fn fetch_checkout<'a>(
        &'a self,
        _session_ref: &'a ProviderRef,
    ) -> AdapterFuture<'a, ProviderCheckout> {
        Box::pin(async { Err(AdapterError::Unavailable) })
    }

    /// The request header that carries this provider's signature.
    fn signature_header(&self) -> &'static str;

    /// Checks the signature over the raw body bytes (constant time) and the
    /// time window, then parses the event. CPU only, hence not async.
    fn verify_webhook(
        &self,
        signature: Option<&str>,
        body: &[u8],
        now: DateTime<Utc>,
    ) -> Result<WebhookEvent, WebhookRejected>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// A provider answer becomes the event its lost webhook carried; an
    /// open session is no event.
    #[test]
    fn a_terminal_checkout_reads_as_its_webhook_event() {
        let session = ProviderRef::try_from("cs_1".to_owned()).expect("ref");
        let subscription = ProviderRef::try_from("sub_1".to_owned()).expect("ref");
        let end = DateTime::from_timestamp(1_796_000_000, 0).expect("time");
        assert_eq!(ProviderCheckout::Open.event(session.clone()), None);
        assert_eq!(
            ProviderCheckout::Completed {
                subscription_ref: subscription.clone(),
                plan_id: "paid_1m".into(),
                current_period_end: end,
            }
            .event(session.clone()),
            Some(EventKind::CheckoutCompleted {
                checkout_ref: session.clone(),
                subscription_ref: subscription,
                plan_id: "paid_1m".into(),
                current_period_end: end,
            })
        );
        assert_eq!(
            ProviderCheckout::Failed {
                error_code: CheckoutError::PaymentFailed
            }
            .event(session.clone()),
            Some(EventKind::CheckoutFailed {
                checkout_ref: session.clone(),
                error_code: CheckoutError::PaymentFailed,
            })
        );
        assert_eq!(
            ProviderCheckout::Expired.event(session.clone()),
            Some(EventKind::CheckoutExpired {
                checkout_ref: session
            })
        );
    }

    /// A provider that is always down: enough to show the trait is object
    /// safe and its futures are `Send`.
    #[derive(Debug)]
    struct Down;

    impl ProviderAdapter for Down {
        fn create_checkout<'a>(
            &'a self,
            _: Uuid,
            _: &'a str,
        ) -> AdapterFuture<'a, CheckoutSession> {
            Box::pin(async { Err(AdapterError::Unavailable) })
        }
        fn revoke_checkout<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
            Box::pin(async { Err(AdapterError::Unavailable) })
        }
        fn change_plan<'a>(
            &'a self,
            _: &'a ProviderRef,
            _: &'a str,
            _: ChangeTiming,
        ) -> AdapterFuture<'a, ()> {
            Box::pin(async { Err(AdapterError::Unavailable) })
        }
        fn cancel_at_period_end<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
            Box::pin(async { Err(AdapterError::Unavailable) })
        }
        fn cancel_now<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
            Box::pin(async { Err(AdapterError::Unavailable) })
        }
        fn resume<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
            Box::pin(async { Err(AdapterError::Unavailable) })
        }
        fn fetch_subscription<'a>(
            &'a self,
            _: &'a ProviderRef,
        ) -> AdapterFuture<'a, ProviderSubscription> {
            Box::pin(async { Err(AdapterError::Unavailable) })
        }
        fn signature_header(&self) -> &'static str {
            "Down-Signature"
        }
        fn verify_webhook(
            &self,
            signature: Option<&str>,
            _: &[u8],
            _: DateTime<Utc>,
        ) -> Result<WebhookEvent, WebhookRejected> {
            match signature {
                None => Err(WebhookRejected::Unauthorized),
                Some(_) => Err(WebhookRejected::Malformed("envelope")),
            }
        }
    }

    fn assert_send<T: Send>(value: T) -> T {
        value
    }

    #[tokio::test]
    async fn adapters_are_shared_as_trait_objects() {
        let adapter: Arc<dyn ProviderAdapter> = Arc::new(Down);
        let sub = ProviderRef::try_from("sub_1".to_owned()).expect("valid ref");
        let checkout = assert_send(adapter.create_checkout(Uuid::nil(), "paid_1m"));
        assert_eq!(checkout.await, Err(AdapterError::Unavailable));
        assert_eq!(
            adapter.fetch_subscription(&sub).await,
            Err(AdapterError::Unavailable)
        );
        assert_eq!(
            adapter.verify_webhook(None, b"{}", Utc::now()),
            Err(WebhookRejected::Unauthorized)
        );
    }
}
