//! The process in-process: control handles change what the receiver gets,
//! every delivery is signed, the page has nothing to type into.

use super::config::Config;
use super::receiver::{Receiver, call};
use super::{bind, config};
use chrono::Utc;
use metrilark_billing::adapter::{AdapterError, ProviderAdapter};
use metrilark_billing::fake::FakeAdapter;
use metrilark_billing::webhook::{EventKind, WebhookEvent};
use secrecy::SecretString;
use serde_json::json;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Synthetic test key: never a stand or CI key.
const KEY: &str = "fake-provider-unit-test-signing-key-32b";
const QUIET: Duration = Duration::from_millis(300);
const WAIT: Duration = Duration::from_secs(5);

struct Harness {
    origin: String,
    adapter: FakeAdapter,
    receiver: Receiver,
}

impl Harness {
    async fn start() -> Self {
        let receiver = Receiver::start().await.expect("receiver");
        let url = receiver.url().to_owned();
        let config = Config::from_lookup(|name| match name {
            config::WEBHOOK_URL => Some(url.clone()),
            config::SIGNING_KEY_VALUE => Some(KEY.to_owned()),
            _ => None,
        })
        .expect("config");
        let (listener, router) = bind(config).await.expect("bind");
        let origin = format!("http://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move { axum::serve(listener, router).await });
        let adapter = FakeAdapter::new(&origin, &SecretString::from(KEY)).expect("adapter");
        Self {
            origin,
            adapter,
            receiver,
        }
    }

    async fn control(&self, name: &str, body: serde_json::Value) -> u16 {
        let url = format!("{}/control/{name}", self.origin);
        call("POST", &url, Some(body))
            .await
            .expect("control")
            .status
    }

    async fn checkout(&self) -> String {
        let session = self
            .adapter
            .create_checkout(Uuid::new_v4(), "paid_1m")
            .await
            .expect("checkout");
        session.session_ref.as_str().to_owned()
    }

    async fn press(&self, checkout_ref: &str, button: &str) -> u16 {
        let url = format!("{}/checkout/{checkout_ref}/{button}", self.origin);
        call("POST", &url, None).await.expect("button").status
    }

    /// The next delivery, checked the way the API checks it.
    async fn event(&mut self) -> WebhookEvent {
        let delivery = self.receiver.next(WAIT).await.expect("a delivery");
        assert_eq!(delivery.content_type.as_deref(), Some("application/json"));
        self.adapter
            .verify_webhook(delivery.signature.as_deref(), &delivery.body, Utc::now())
            .expect("signed with the stand key")
    }

    async fn quiet(&mut self) -> bool {
        self.receiver.next(QUIET).await.is_none()
    }
}

fn kind_name(event: &WebhookEvent) -> &'static str {
    match event.kind {
        EventKind::CheckoutCompleted { .. } => "checkout.completed",
        EventKind::CheckoutFailed { .. } => "checkout.failed",
        EventKind::SubscriptionUpdated { .. } => "subscription.updated",
        _ => "other",
    }
}

#[tokio::test]
async fn pay_delivers_completed_then_updated_signed() {
    let mut fake = Harness::start().await;
    let checkout_ref = fake.checkout().await;
    assert_eq!(fake.press(&checkout_ref, "pay").await, 200);
    let first = fake.event().await;
    let second = fake.event().await;
    assert_eq!(
        [kind_name(&first), kind_name(&second)],
        ["checkout.completed", "subscription.updated"]
    );
    assert!(fake.quiet().await);
    assert_eq!(fake.press(&checkout_ref, "pay").await, 409);
}

#[tokio::test]
async fn control_reorder_holds_then_releases_newest_first() {
    let mut fake = Harness::start().await;
    let checkout_ref = fake.checkout().await;
    assert_eq!(
        fake.control("reorder", json!({ "enabled": true })).await,
        204
    );
    assert_eq!(fake.press(&checkout_ref, "pay").await, 200);
    assert!(fake.quiet().await, "held while reorder is on");
    assert_eq!(
        fake.control("reorder", json!({ "enabled": false })).await,
        204
    );
    let first = fake.event().await;
    let second = fake.event().await;
    assert_eq!(
        [kind_name(&first), kind_name(&second)],
        ["subscription.updated", "checkout.completed"]
    );
}

#[tokio::test]
async fn control_drop_loses_the_next_events_only() {
    let mut fake = Harness::start().await;
    let checkout_ref = fake.checkout().await;
    assert_eq!(fake.control("drop", json!({ "count": 1 })).await, 204);
    assert_eq!(fake.press(&checkout_ref, "pay").await, 200);
    assert_eq!(kind_name(&fake.event().await), "subscription.updated");
    assert!(fake.quiet().await);
    let declined = fake.checkout().await;
    assert_eq!(fake.press(&declined, "decline").await, 200);
    assert_eq!(kind_name(&fake.event().await), "checkout.failed");
}

#[tokio::test]
async fn control_repeat_sends_the_same_event_again() {
    let mut fake = Harness::start().await;
    let checkout_ref = fake.checkout().await;
    assert_eq!(fake.control("repeat", json!({ "times": 3 })).await, 204);
    assert_eq!(fake.press(&checkout_ref, "decline").await, 200);
    let ids: Vec<_> = [fake.event().await, fake.event().await, fake.event().await]
        .iter()
        .map(|event| event.id.as_str().to_owned())
        .collect();
    assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
    assert!(fake.quiet().await);
}

#[tokio::test]
async fn control_delay_holds_back_every_delivery() {
    let mut fake = Harness::start().await;
    let checkout_ref = fake.checkout().await;
    assert_eq!(fake.control("delay", json!({ "ms": 400 })).await, 204);
    let pressed = Instant::now();
    assert_eq!(fake.press(&checkout_ref, "decline").await, 200);
    fake.event().await;
    assert!(pressed.elapsed() >= Duration::from_millis(400));
}

#[tokio::test]
async fn control_unavailable_answers_503_to_the_provider_api() {
    let fake = Harness::start().await;
    assert_eq!(
        fake.control("unavailable", json!({ "enabled": true }))
            .await,
        204
    );
    let refused = fake
        .adapter
        .create_checkout(Uuid::new_v4(), "paid_1m")
        .await;
    assert_eq!(refused, Err(AdapterError::Unavailable));
    assert_eq!(
        fake.control("unavailable", json!({ "enabled": false }))
            .await,
        204
    );
    assert!(
        fake.adapter
            .create_checkout(Uuid::new_v4(), "paid_1m")
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn readyz_is_200_even_while_the_provider_api_is_unavailable() {
    let fake = Harness::start().await;
    let readyz = format!("{}/readyz", fake.origin);
    assert_eq!(
        call("GET", &readyz, None).await.expect("readyz").status,
        200
    );
    assert_eq!(
        fake.control("unavailable", json!({ "enabled": true }))
            .await,
        204
    );
    assert_eq!(
        call("GET", &readyz, None).await.expect("readyz").status,
        200
    );
}

#[tokio::test]
async fn control_values_out_of_range_are_422() {
    let fake = Harness::start().await;
    assert_eq!(fake.control("repeat", json!({ "times": 0 })).await, 422);
    assert_eq!(fake.control("repeat", json!({ "times": 11 })).await, 422);
    assert_eq!(fake.control("delay", json!({ "ms": 60_001 })).await, 422);
    assert_eq!(fake.control("drop", json!({ "count": -1 })).await, 422);
    assert_eq!(fake.control("reorder", json!({ "on": true })).await, 422);
}

#[tokio::test]
async fn checkout_page_has_two_buttons_and_nothing_to_type() {
    let fake = Harness::start().await;
    let checkout_ref = fake.checkout().await;
    let url = format!("{}/checkout/{checkout_ref}", fake.origin);
    let page = call("GET", &url, None).await.expect("page");
    assert_eq!(page.status, 200);
    assert!(page.body.contains(">Оплатить</button>"), "{}", page.body);
    assert!(page.body.contains(">Отклонить</button>"), "{}", page.body);
    assert_eq!(page.body.matches("<button").count(), 2);
    for field in ["<input", "<select", "<textarea", "<script", "autocomplete"] {
        assert!(!page.body.contains(field), "{field} in {}", page.body);
    }
    let csp = page.csp.expect("CSP header");
    assert!(csp.contains("default-src 'none'"), "{csp}");
    let missing = format!("{}/checkout/cs_missing", fake.origin);
    assert_eq!(call("GET", &missing, None).await.expect("page").status, 404);
}
