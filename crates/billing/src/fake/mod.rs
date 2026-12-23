//! The `fake` payment provider adapter (4-04 S5), compiled only with the
//! `fake-providers` feature: a client of the `fake-provider` process of
//! `metrilark-testkit` over plain HTTP on the stand's loopback.
//!
//! The process API (JSON, all paths under the configured origin):
//! - `POST /checkouts` `{checkout_id, plan_id}` → `{checkout_ref, expires_at}`;
//! - `POST /checkouts/{ref}/revoke`;
//! - `GET /subscriptions/{ref}` → the provider's view of a subscription;
//! - `POST /subscriptions/{ref}/{change,cancel_at_period_end,cancel_now,resume}`.
//!
//! The payer opens `Checkout.url` = `<page origin>/checkout/<ref>` (OpenAPI
//! `Checkout.url`); the process answers its buttons with signed webhooks.
//! The page origin is the process origin unless the stand serves the page
//! elsewhere (`billing.fake.page_url`, its https site behind Caddy, 4-04 S15).

mod http;
pub mod signature;

use crate::adapter::{
    AdapterError, AdapterFuture, ChangeTiming, CheckoutSession, ProviderAdapter, ProviderCheckout,
    ProviderSubscription, WebhookRejected,
};
use crate::limits::PROVIDER_TIMEOUT;
use crate::webhook::{CheckoutError, ProviderRef, ProviderState, WebhookEvent};
use chrono::{DateTime, SecondsFormat, Utc};
use hyper::Method;
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;
use thiserror::Error;
use uuid::Uuid;

pub use signature::SIGNATURE_HEADER;

/// Shortest signing key; the same floor as
/// `metrilark_core::deploy::FAKE_SIGNING_KEY_MIN_BYTES`, which the API checks
/// at start (a testkit test keeps the two equal).
pub const SIGNING_KEY_MIN_BYTES: usize = 32;

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum FakeAdapterError {
    #[error("billing.fake.url: must be a plain http origin")]
    Origin,
    #[error("billing.fake.page_url: must be an http(s) origin")]
    PageOrigin,
    #[error("billing.fake.signing_key: must be at least {SIGNING_KEY_MIN_BYTES} bytes")]
    SigningKeyTooShort,
}

pub struct FakeAdapter {
    client: http::ProviderClient,
    /// Where the payer's browser opens the checkout page.
    page_origin: String,
    signing_key: SecretSlice<u8>,
}

impl std::fmt::Debug for FakeAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeAdapter")
            .field("client", &self.client)
            .field("page_origin", &self.page_origin)
            .finish_non_exhaustive()
    }
}

impl FakeAdapter {
    /// `origin` is `billing.fake.url`: an exact `http://host[:port]` origin.
    pub fn new(origin: &str, signing_key: &SecretString) -> Result<Self, FakeAdapterError> {
        if !is_plain_http_origin(origin) {
            return Err(FakeAdapterError::Origin);
        }
        let key = signing_key.expose_secret().as_bytes();
        if key.len() < SIGNING_KEY_MIN_BYTES {
            return Err(FakeAdapterError::SigningKeyTooShort);
        }
        Ok(Self {
            client: http::ProviderClient::new(origin.to_owned(), PROVIDER_TIMEOUT),
            page_origin: origin.to_owned(),
            signing_key: SecretSlice::from(key.to_vec()),
        })
    }

    /// `billing.fake.page_url`: the origin the browser reaches the checkout
    /// page at when it is not the process origin the API calls.
    pub fn with_page_origin(self, page_origin: &str) -> Result<Self, FakeAdapterError> {
        if !is_page_origin(page_origin) {
            return Err(FakeAdapterError::PageOrigin);
        }
        Ok(Self {
            page_origin: page_origin.to_owned(),
            ..self
        })
    }

    /// The deadline of one provider call; [`PROVIDER_TIMEOUT`] by default.
    #[must_use]
    pub fn with_timeout(self, timeout: Duration) -> Self {
        Self {
            client: self.client.with_timeout(timeout),
            ..self
        }
    }

    fn checkout_url(&self, session_ref: &ProviderRef) -> String {
        format!("{}/checkout/{}", self.page_origin, session_ref.as_str())
    }

    async fn create(
        &self,
        checkout_id: Uuid,
        plan_id: &str,
    ) -> Result<CheckoutSession, AdapterError> {
        let body = json!({ "checkout_id": checkout_id.to_string(), "plan_id": plan_id });
        let created: CheckoutCreated = self
            .client
            .read(Method::POST, "/checkouts", Some(body))
            .await?;
        Ok(CheckoutSession {
            url: self.checkout_url(&created.checkout_ref),
            session_ref: created.checkout_ref,
            expires_at: created.expires_at,
        })
    }

    async fn subscription_call(
        &self,
        subscription_ref: &ProviderRef,
        action: &str,
        body: Option<serde_json::Value>,
    ) -> Result<(), AdapterError> {
        let path = format!("/subscriptions/{}/{action}", subscription_ref.as_str());
        self.client.send(Method::POST, &path, body).await
    }
}

/// `POST /checkouts` answer.
#[derive(Deserialize)]
struct CheckoutCreated {
    checkout_ref: ProviderRef,
    expires_at: Option<DateTime<Utc>>,
}

/// `GET /checkouts/{ref}` answer.
#[derive(Deserialize)]
struct CheckoutView {
    checkout_ref: ProviderRef,
    state: String,
    plan_id: String,
    subscription_ref: Option<ProviderRef>,
    current_period_end: Option<DateTime<Utc>>,
    error_code: Option<CheckoutError>,
}

impl CheckoutView {
    fn into_checkout(self) -> Result<ProviderCheckout, AdapterError> {
        match (
            self.state.as_str(),
            self.subscription_ref,
            self.current_period_end,
        ) {
            ("open", ..) => Ok(ProviderCheckout::Open),
            ("completed", Some(subscription_ref), Some(current_period_end)) => {
                Ok(ProviderCheckout::Completed {
                    subscription_ref,
                    plan_id: self.plan_id,
                    current_period_end,
                })
            }
            ("failed", ..) => Ok(ProviderCheckout::Failed {
                error_code: self.error_code.unwrap_or(CheckoutError::ProviderError),
            }),
            ("expired", ..) => Ok(ProviderCheckout::Expired),
            _ => Err(AdapterError::InvalidResponse),
        }
    }
}

/// `GET /subscriptions/{ref}` answer.
#[derive(Deserialize)]
struct SubscriptionView {
    subscription_ref: ProviderRef,
    state: ProviderState,
    plan_id: String,
    current_period_end: Option<DateTime<Utc>>,
    cancel_at_period_end: bool,
    canceled_at: Option<DateTime<Utc>>,
    scheduled_plan_id: Option<String>,
}

impl From<SubscriptionView> for ProviderSubscription {
    fn from(view: SubscriptionView) -> Self {
        Self {
            subscription_ref: view.subscription_ref,
            state: view.state,
            plan_id: view.plan_id,
            current_period_end: view.current_period_end,
            cancel_at_period_end: view.cancel_at_period_end,
            canceled_at: view.canceled_at,
            scheduled_plan_id: view.scheduled_plan_id,
        }
    }
}

fn effective_at(timing: ChangeTiming) -> Option<String> {
    match timing {
        ChangeTiming::Now => None,
        ChangeTiming::At(at) => Some(at.to_rfc3339_opts(SecondsFormat::Secs, true)),
    }
}

impl ProviderAdapter for FakeAdapter {
    fn create_checkout<'a>(
        &'a self,
        checkout_id: Uuid,
        plan_id: &'a str,
    ) -> AdapterFuture<'a, CheckoutSession> {
        Box::pin(self.create(checkout_id, plan_id))
    }

    fn revoke_checkout<'a>(&'a self, session_ref: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        Box::pin(async move {
            let path = format!("/checkouts/{}/revoke", session_ref.as_str());
            self.client.send(Method::POST, &path, None).await
        })
    }

    fn change_plan<'a>(
        &'a self,
        subscription_ref: &'a ProviderRef,
        plan_id: &'a str,
        timing: ChangeTiming,
    ) -> AdapterFuture<'a, ()> {
        let body = json!({ "plan_id": plan_id, "effective_at": effective_at(timing) });
        Box::pin(self.subscription_call(subscription_ref, "change", Some(body)))
    }

    fn cancel_at_period_end<'a>(
        &'a self,
        subscription_ref: &'a ProviderRef,
    ) -> AdapterFuture<'a, ()> {
        Box::pin(self.subscription_call(subscription_ref, "cancel_at_period_end", None))
    }

    fn cancel_now<'a>(&'a self, subscription_ref: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        Box::pin(self.subscription_call(subscription_ref, "cancel_now", None))
    }

    fn resume<'a>(&'a self, subscription_ref: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        Box::pin(self.subscription_call(subscription_ref, "resume", None))
    }

    fn fetch_subscription<'a>(
        &'a self,
        subscription_ref: &'a ProviderRef,
    ) -> AdapterFuture<'a, ProviderSubscription> {
        Box::pin(async move {
            let path = format!("/subscriptions/{}", subscription_ref.as_str());
            let view: SubscriptionView = self.client.read(Method::GET, &path, None).await?;
            // An answer about another subscription is not an answer.
            if view.subscription_ref != *subscription_ref {
                return Err(AdapterError::InvalidResponse);
            }
            Ok(view.into())
        })
    }

    fn fetch_checkout<'a>(
        &'a self,
        session_ref: &'a ProviderRef,
    ) -> AdapterFuture<'a, ProviderCheckout> {
        Box::pin(async move {
            let path = format!("/checkouts/{}", session_ref.as_str());
            let view: CheckoutView = self.client.read(Method::GET, &path, None).await?;
            // An answer about another session is not an answer.
            if view.checkout_ref != *session_ref {
                return Err(AdapterError::InvalidResponse);
            }
            view.into_checkout()
        })
    }

    fn signature_header(&self) -> &'static str {
        SIGNATURE_HEADER
    }

    fn verify_webhook(
        &self,
        signature: Option<&str>,
        body: &[u8],
        now: DateTime<Utc>,
    ) -> Result<WebhookEvent, WebhookRejected> {
        let key = self.signing_key.expose_secret();
        if !signature.is_some_and(|header| signature::verify(key, header, body, now)) {
            return Err(WebhookRejected::Unauthorized);
        }
        WebhookEvent::parse(body).map_err(|malformed| WebhookRejected::Malformed(malformed.0))
    }
}

/// `http://host[:port]` and nothing more: the fake runs on the stand's
/// loopback without TLS, and `Checkout.url` is built from this origin.
fn is_plain_http_origin(raw: &str) -> bool {
    raw.strip_prefix("http://").is_some_and(is_authority)
}

fn is_page_origin(raw: &str) -> bool {
    is_plain_http_origin(raw) || raw.strip_prefix("https://").is_some_and(is_authority)
}

fn is_authority(authority: &str) -> bool {
    !authority.is_empty()
        && authority
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(len: usize) -> SecretString {
        SecretString::from("k".repeat(len))
    }

    #[test]
    fn adapter_needs_a_plain_http_origin_and_a_32_byte_key() {
        for origin in [
            "http://127.0.0.1:9300",
            "http://localhost",
            "http://[::1]:9300",
        ] {
            assert!(FakeAdapter::new(origin, &key(32)).is_ok(), "{origin}");
        }
        for origin in [
            "",
            "http://",
            "https://127.0.0.1:9300",
            "127.0.0.1:9300",
            "http://127.0.0.1:9300/",
            "http://user@127.0.0.1",
            "http://127.0.0.1?x=1",
        ] {
            assert_eq!(
                FakeAdapter::new(origin, &key(32)).map(drop),
                Err(FakeAdapterError::Origin),
                "{origin}"
            );
        }
        assert_eq!(
            FakeAdapter::new("http://127.0.0.1:9300", &key(31)).map(drop),
            Err(FakeAdapterError::SigningKeyTooShort)
        );
    }

    #[test]
    fn checkout_url_starts_with_the_page_origin() {
        let process = FakeAdapter::new("http://127.0.0.1:9300", &key(32)).expect("adapter");
        let session = ProviderRef::try_from("fcs_1".to_owned()).expect("ref");
        assert_eq!(
            process.checkout_url(&session),
            "http://127.0.0.1:9300/checkout/fcs_1"
        );
        let page = process
            .with_page_origin("https://fake-provider.metrilark.localhost:8443")
            .expect("page origin");
        assert_eq!(
            page.checkout_url(&session),
            "https://fake-provider.metrilark.localhost:8443/checkout/fcs_1"
        );
        // The API still calls the process itself.
        assert!(format!("{:?}", page.client).contains("http://127.0.0.1:9300"));
        for origin in [
            "",
            "https://",
            "ftp://fake-provider.test",
            "https://fake-provider.test/",
            "https://user@fake-provider.test",
            "https://fake-provider.test?x=1",
        ] {
            let adapter = FakeAdapter::new("http://127.0.0.1:9300", &key(32)).expect("adapter");
            assert_eq!(
                adapter.with_page_origin(origin).map(drop),
                Err(FakeAdapterError::PageOrigin),
                "{origin}"
            );
        }
    }

    #[test]
    fn debug_never_shows_the_signing_key() {
        let secret = "fake-debug-signing-key-32-bytes-or-more";
        let adapter = FakeAdapter::new("http://127.0.0.1:9300", &SecretString::from(secret))
            .expect("valid adapter");
        let shown = format!("{adapter:?}");
        assert!(!shown.contains(secret), "{shown}");
        assert!(shown.contains("127.0.0.1:9300"), "{shown}");
    }

    #[test]
    fn checkout_url_is_the_origin_and_the_session_ref() {
        let adapter = FakeAdapter::new("http://127.0.0.1:9300", &key(32)).expect("valid adapter");
        let session = ProviderRef::try_from("cs_1".to_owned()).expect("valid ref");
        assert_eq!(
            adapter.checkout_url(&session),
            "http://127.0.0.1:9300/checkout/cs_1"
        );
    }

    #[test]
    fn verify_webhook_rejects_unsigned_and_reads_signed_events() {
        let secret = "metrilark-fake-test-signing-key-not-a-secret";
        let adapter = FakeAdapter::new("http://127.0.0.1:9300", &SecretString::from(secret))
            .expect("valid adapter");
        let body = br#"{"id":"evt_1","type":"checkout.expired","created":1796000000,"data":{"checkout_ref":"cs_1"}}"#;
        let now = DateTime::from_timestamp(1_796_000_010, 0).expect("test timestamp");
        let header = signature::sign(secret.as_bytes(), now.timestamp(), body);
        assert_eq!(
            adapter.verify_webhook(None, body, now),
            Err(WebhookRejected::Unauthorized)
        );
        let event = adapter
            .verify_webhook(Some(&header), body, now)
            .expect("signed event");
        assert_eq!(event.id.as_str(), "evt_1");
        let malformed = br#"{"id":"evt_2","type":"checkout.expired","created":1,"data":{}}"#;
        let header = signature::sign(secret.as_bytes(), now.timestamp(), malformed);
        assert_eq!(
            adapter.verify_webhook(Some(&header), malformed, now),
            Err(WebhookRejected::Malformed("data.checkout_ref"))
        );
    }
}
