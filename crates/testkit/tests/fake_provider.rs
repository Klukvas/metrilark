//! The `fake-provider` binary as the stand runs it, driven through the
//! `fake` adapter of the API (4-04 S5).

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use chrono::Utc;
use metrilark_billing::adapter::{AdapterError, ChangeTiming, ProviderAdapter, ProviderCheckout};
use metrilark_billing::fake::{FakeAdapter, SIGNING_KEY_MIN_BYTES};
use metrilark_billing::webhook::{EventKind, ProviderRef, ProviderState, WebhookEvent};
use metrilark_testkit::Process;
use metrilark_testkit::fake_provider::LISTENER;
use metrilark_testkit::fake_provider::config::{
    LISTEN, SIGNING_KEY_FILE, SIGNING_KEY_VALUE, WEBHOOK_URL,
};
use metrilark_testkit::fake_provider::receiver::{Receiver, call};
use secrecy::SecretString;
use serde_json::json;
use std::process::{Command, Stdio};
use std::time::Duration;
use uuid::Uuid;

/// Synthetic test key: never a stand or CI key.
const KEY: &str = "fake-provider-process-test-signing-key";
const WAIT: Duration = Duration::from_secs(10);
const BINARY: &str = env!("CARGO_BIN_EXE_fake-provider");

fn fake_command(env: &[(&str, &str)]) -> Command {
    let mut command = Command::new(BINARY);
    command
        .env_clear()
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

struct Stand {
    process: Process,
    origin: String,
    adapter: FakeAdapter,
    receiver: Receiver,
}

impl Stand {
    async fn start() -> Self {
        let receiver = Receiver::start().await.expect("receiver");
        let command = fake_command(&[(WEBHOOK_URL, receiver.url()), (SIGNING_KEY_VALUE, KEY)]);
        let process = Process::spawn(command);
        let addr = tokio::task::block_in_place(|| process.listener_addr(LISTENER));
        assert!(addr.ip().is_loopback(), "{addr}");
        let origin = format!("http://{addr}");
        let adapter = FakeAdapter::new(&origin, &SecretString::from(KEY)).expect("adapter");
        Self {
            process,
            origin,
            adapter,
            receiver,
        }
    }

    async fn event(&mut self) -> WebhookEvent {
        let delivery = self.receiver.next(WAIT).await.expect("a delivery");
        self.adapter
            .verify_webhook(delivery.signature.as_deref(), &delivery.body, Utc::now())
            .expect("signed with the stand key")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_adapter_roundtrip() {
    let mut stand = Stand::start().await;
    let session = stand
        .adapter
        .create_checkout(Uuid::new_v4(), "paid_1m")
        .await
        .expect("checkout");
    let page_url = format!("{}/checkout/{}", stand.origin, session.session_ref.as_str());
    assert_eq!(
        session.url, page_url,
        "Checkout.url = <origin>/checkout/<ref>"
    );
    assert!(session.expires_at.is_some_and(|at| at > Utc::now()));

    let page = call("GET", &session.url, None).await.expect("page");
    assert!(page.body.contains("Оплатить") && page.body.contains("Отклонить"));
    let paid = call("POST", &format!("{page_url}/pay"), None)
        .await
        .expect("pay");
    assert_eq!(paid.status, 200);

    let EventKind::CheckoutCompleted {
        checkout_ref,
        subscription_ref,
        plan_id,
        ..
    } = stand.event().await.kind
    else {
        panic!("checkout.completed first");
    };
    assert_eq!(checkout_ref, session.session_ref);
    assert_eq!(plan_id, "paid_1m");
    let EventKind::SubscriptionUpdated { state, .. } = stand.event().await.kind else {
        panic!("subscription.updated second");
    };
    assert_eq!(state, ProviderState::Active);

    let view = stand
        .adapter
        .fetch_subscription(&subscription_ref)
        .await
        .expect("subscription");
    assert_eq!(
        (view.state, view.plan_id.as_str()),
        (ProviderState::Active, "paid_1m")
    );
    assert!(!view.cancel_at_period_end);

    stand
        .adapter
        .cancel_at_period_end(&subscription_ref)
        .await
        .expect("cancel at period end");
    assert!(matches!(
        stand.event().await.kind,
        EventKind::SubscriptionCancelScheduled { .. }
    ));
    stand
        .adapter
        .resume(&subscription_ref)
        .await
        .expect("resume");
    assert!(matches!(
        stand.event().await.kind,
        EventKind::SubscriptionResumed { .. }
    ));
    let next_window = Utc::now() + chrono::TimeDelta::hours(1);
    stand
        .adapter
        .change_plan(
            &subscription_ref,
            "paid_100k",
            ChangeTiming::At(next_window),
        )
        .await
        .expect("downgrade");
    stand.event().await;
    let view = stand
        .adapter
        .fetch_subscription(&subscription_ref)
        .await
        .expect("view");
    assert_eq!(view.scheduled_plan_id.as_deref(), Some("paid_100k"));

    stand
        .adapter
        .cancel_now(&subscription_ref)
        .await
        .expect("cancel now");
    assert!(matches!(
        stand.event().await.kind,
        EventKind::SubscriptionCanceled { .. }
    ));
    assert_eq!(
        stand.adapter.resume(&subscription_ref).await,
        Err(AdapterError::Refused)
    );
    stand.process.terminate();
    assert!(tokio::task::block_in_place(|| stand.process.wait()).success());
}

/// A payment whose webhooks `/control/drop` swallowed: the API learns it
/// only by asking, and the session names the same subscription the
/// provider then reports.
#[tokio::test(flavor = "multi_thread")]
async fn fake_adapter_reads_a_checkout_whose_webhook_was_dropped() {
    let mut stand = Stand::start().await;
    let session = stand
        .adapter
        .create_checkout(Uuid::new_v4(), "paid_1m")
        .await
        .expect("checkout");
    assert_eq!(
        stand.adapter.fetch_checkout(&session.session_ref).await,
        Ok(ProviderCheckout::Open)
    );
    let drop = format!("{}/control/drop", stand.origin);
    let dropped = call("POST", &drop, Some(json!({ "count": 2 }))).await;
    assert_eq!(dropped.expect("control").status, 204);
    let paid = call("POST", &format!("{}/pay", session.url), None)
        .await
        .expect("pay");
    assert_eq!(paid.status, 200);
    assert!(
        stand.receiver.next(Duration::from_secs(1)).await.is_none(),
        "both webhooks dropped"
    );

    let Ok(ProviderCheckout::Completed {
        subscription_ref,
        plan_id,
        current_period_end,
    }) = stand.adapter.fetch_checkout(&session.session_ref).await
    else {
        panic!("a paid session reads as completed");
    };
    assert_eq!(plan_id, "paid_1m");
    let view = stand
        .adapter
        .fetch_subscription(&subscription_ref)
        .await
        .expect("subscription");
    assert_eq!(view.state, ProviderState::Active);
    assert_eq!(view.current_period_end, Some(current_period_end));
    let unknown = ProviderRef::try_from("cs_unknown".to_owned()).expect("valid ref");
    assert_eq!(
        stand.adapter.fetch_checkout(&unknown).await,
        Err(AdapterError::Refused)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_adapter_unavailable_maps_to_provider_down() {
    let stand = Stand::start().await;
    let unavailable = format!("{}/control/unavailable", stand.origin);
    let on = call("POST", &unavailable, Some(json!({ "enabled": true }))).await;
    assert_eq!(on.expect("control").status, 204);
    let sub = ProviderRef::try_from("sub_any".to_owned()).expect("valid ref");
    assert_eq!(
        stand
            .adapter
            .create_checkout(Uuid::new_v4(), "paid_1m")
            .await,
        Err(AdapterError::Unavailable)
    );
    assert_eq!(
        stand.adapter.fetch_subscription(&sub).await,
        Err(AdapterError::Unavailable)
    );
    let session = ProviderRef::try_from("cs_any".to_owned()).expect("valid ref");
    assert_eq!(
        stand.adapter.fetch_checkout(&session).await,
        Err(AdapterError::Unavailable)
    );

    // A provider that is gone: connection refused, also within the deadline.
    let origin = stand.origin.clone();
    drop(stand);
    let gone = FakeAdapter::new(&origin, &SecretString::from(KEY))
        .expect("adapter")
        .with_timeout(Duration::from_secs(2));
    assert_eq!(gone.cancel_now(&sub).await, Err(AdapterError::Unavailable));
}

#[test]
fn refuses_to_start_without_a_usable_key_or_off_loopback() {
    let url = (
        WEBHOOK_URL,
        "http://127.0.0.1:9/api/v1/billing/webhooks/fake",
    );
    let short = &KEY[..SIGNING_KEY_MIN_BYTES - 1];
    let cases: [&[(&str, &str)]; 5] = [
        &[url],
        &[url, (SIGNING_KEY_VALUE, short)],
        &[url, (SIGNING_KEY_FILE, "/nonexistent/fake-key")],
        &[url, (SIGNING_KEY_VALUE, KEY), (LISTEN, "0.0.0.0:0")],
        &[(SIGNING_KEY_VALUE, KEY)],
    ];
    for env in cases {
        let mut process = Process::spawn(fake_command(env));
        let status = process.wait();
        assert_eq!(status.code(), Some(78), "{env:?}");
        let stderr = process.stderr();
        assert!(stderr.starts_with("fake-provider: "), "{stderr}");
        assert!(!stderr.contains(short), "the key never shows: {stderr}");
        assert!(process.stdout().is_empty(), "no listener line");
    }
}

#[test]
fn signing_key_floor_matches_the_api_gate() {
    assert_eq!(
        SIGNING_KEY_MIN_BYTES,
        metrilark_core::deploy::FAKE_SIGNING_KEY_MIN_BYTES
    );
}
