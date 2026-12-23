//! Checkouts whose webhook was lost (4-04 fetch_checkout): the
//! reconciliation asks the provider and writes its terminal answer as the
//! webhook would; the late webhook then changes nothing, and an unanswered
//! provider leaves every checkout as it was with a warning only.
use super::{PROVIDER, TestProvider, app, member, organization, psql, settings, since};
use chrono::{DateTime, Utc};
use metrilark_billing::adapter::{ProviderAdapter, ProviderCheckout, ProviderSubscription};
use metrilark_billing::reconcile::Ending;
use metrilark_billing::webhook::{EventId, EventKind, ProviderRef, ProviderState, WebhookEvent};
use metrilark_storage::billing::{PgReconcile, ProviderHandle, Received};
use std::io::Write;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

fn session(org: Uuid) -> String {
    format!("cs_{}", org.simple())
}

fn subscription(org: Uuid) -> ProviderRef {
    ProviderRef::try_from(format!("sub_{}", org.simple())).expect("ref")
}

/// A whole-second period end, so the stored row matches the provider's.
fn period_end() -> DateTime<Utc> {
    let now = Utc::now().timestamp();
    DateTime::from_timestamp(now + 30 * 24 * 3600, 0).expect("period end")
}

/// An organization with a `paid_1m` checkout at the test provider, opened
/// two hours ago: `pending`, or already `expired` by our timer.
fn checkout(label: &str, state: &str) -> Uuid {
    let owner = member(&app(), label);
    let org = organization(&owner, None);
    psql(
        "postgres",
        &[
            ("org", org.to_string()),
            ("ref", session(org)),
            ("state", state.to_owned()),
        ],
        "INSERT INTO public.checkout (organization_id,plan_id,state,provider,provider_session_ref,url,created_at,expires_at,terminal_at)
         VALUES (:'org','paid_1m',:'state','test',:'ref',
                 CASE WHEN :'state'='pending' THEN 'https://provider.test/checkout/'||:'ref' END,
                 now()-interval '2 hours',now()+interval '22 hours',
                 CASE WHEN :'state'='expired' THEN now()-interval '1 minute' END);",
    );
    org
}

/// Checkout, subscription and the latest version, without update times.
fn snapshot(org: Uuid) -> String {
    psql(
        "postgres",
        &[("org", org.to_string())],
        "SELECT 'out|' || concat_ws(';',
           (SELECT state || ',' || (url IS NULL) || ',' || coalesce(terminal_at::text,'-') FROM public.checkout WHERE organization_id=:'org'),
           (SELECT plan_id || ',' || state || ',' || coalesce(provider_ref,'-') || ',' || coalesce(current_period_end::text,'-') FROM public.subscription WHERE organization_id=:'org'),
           (SELECT count(*) || ',' || max(version) FROM public.plan_version WHERE organization_id=:'org'),
           (SELECT plan_id FROM public.plan_version WHERE organization_id=:'org' ORDER BY version DESC LIMIT 1));",
    )["out"]
        .clone()
}

fn pays(provider: &TestProvider, org: Uuid, end: DateTime<Utc>) {
    provider.checkouts.lock().expect("checkouts").insert(
        session(org),
        ProviderCheckout::Completed {
            subscription_ref: subscription(org),
            plan_id: "paid_1m".into(),
            current_period_end: end,
        },
    );
    provider
        .subscriptions
        .lock()
        .expect("subscriptions")
        .insert(
            subscription(org).as_str().to_owned(),
            ProviderSubscription {
                subscription_ref: subscription(org),
                state: ProviderState::Active,
                plan_id: "paid_1m".into(),
                current_period_end: Some(end),
                cancel_at_period_end: false,
                canceled_at: None,
                scheduled_plan_id: None,
            },
        );
}

/// The lost `checkout.completed`, delivered late through the webhook's own
/// storage path, stale branch included, as `receive` runs it.
async fn late_webhook(provider: &TestProvider, org: Uuid, end: DateTime<Utc>) {
    let event = WebhookEvent {
        id: EventId::try_from(format!("evt_late_{}", org.simple())).expect("event id"),
        created: Utc::now() - chrono::TimeDelta::minutes(90),
        kind: EventKind::CheckoutCompleted {
            checkout_ref: ProviderRef::try_from(session(org)).expect("ref"),
            subscription_ref: subscription(org),
            plan_id: "paid_1m".into(),
            current_period_end: end,
        },
    };
    let tenancy = app().tenancy;
    let received = tenancy
        .receive_webhook(PROVIDER, &event, &[7; 32])
        .await
        .expect("webhook");
    if let Received::Stale {
        organization,
        subscription_ref,
    } = received
    {
        let snapshot = provider
            .fetch_subscription(&subscription_ref)
            .await
            .expect("provider state");
        tenancy
            .apply_provider_state(PROVIDER, &event.id, organization, &snapshot)
            .await
            .expect("provider state");
    }
}

/// A pending checkout and one our timer expired, both paid at the provider,
/// and one still open there: the first two complete with an active
/// subscription and its version, the open one waits; a second pass and the
/// late webhook change nothing.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn billing_reconcile_completes_checkout_after_lost_webhook() {
    let provider = TestProvider::default();
    let handles = [ProviderHandle {
        name: PROVIDER,
        adapter: &provider,
    }];
    let reconcile = PgReconcile::new(&settings("cp_api")).expect("reconcile");
    let (pending, expired, open) = (
        checkout("lost-webhook-pending", "pending"),
        checkout("lost-webhook-expired", "expired"),
        checkout("lost-webhook-open", "pending"),
    );
    let end = period_end();
    pays(&provider, pending, end);
    pays(&provider, expired, end);
    provider
        .checkouts
        .lock()
        .expect("checkouts")
        .insert(session(open), ProviderCheckout::Open);
    let waiting = snapshot(open);
    let scope = [pending, expired, open];

    let report = reconcile.reconcile_for(&handles, since(), &scope).await;
    assert_eq!(report.ending, Ending::Reconciled, "{report:?}");
    assert_eq!(report.counts.checkouts, 2);
    for org in [pending, expired] {
        let done = snapshot(org);
        let parts: Vec<&str> = done.split(';').collect();
        assert!(parts[0].starts_with("completed,true,"), "{done}");
        assert!(!parts[0].ends_with(",-"), "terminal_at set: {done}");
        let paid = format!("paid_1m,active,{},", subscription(org).as_str());
        assert!(parts[1].starts_with(&paid), "{done}");
        assert_eq!(parts[3], "paid_1m", "the paid plan's version: {done}");
    }
    assert_eq!(snapshot(open), waiting, "an open session waits");

    let settled = (snapshot(pending), snapshot(expired));
    let again = reconcile.reconcile_for(&handles, since(), &scope).await;
    assert_eq!(
        (again.ending, again.counts.checkouts),
        (Ending::Reconciled, 0)
    );
    late_webhook(&provider, pending, end).await;
    assert_eq!((snapshot(pending), snapshot(expired)), settled);
}

/// A live `paid_1m` subscription of `org` at the test provider under
/// `subscription_ref`, as a webhook would have bound it, ending at `end` (so
/// the subscription pass finds it equal to the provider's).
fn live(org: Uuid, subscription_ref: &str, end: DateTime<Utc>) {
    psql(
        "postgres",
        &[
            ("org", org.to_string()),
            ("ref", subscription_ref.to_owned()),
            ("end", end.to_rfc3339()),
        ],
        "INSERT INTO public.subscription (organization_id,plan_id,state,current_period_end,provider,provider_ref)
         VALUES (:'org','paid_1m','active',:'end','test',:'ref');",
    );
}

/// The customer paid checkout B (bound, live), then also the checkout A our
/// timer had expired: the provider's answer about A must not replace the
/// live binding, and A stays as it is. A checkout whose answer names exactly
/// the live binding is closed without a write.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn billing_reconcile_checkout_never_rebinds_a_live_subscription() {
    let provider = TestProvider::default();
    let handles = [ProviderHandle {
        name: PROVIDER,
        adapter: &provider,
    }];
    let reconcile = PgReconcile::new(&settings("cp_api")).expect("reconcile");
    let (rebind, bound) = (
        checkout("sweep-rebind", "expired"),
        checkout("sweep-bound", "pending"),
    );
    let end = period_end();
    live(rebind, &format!("live_{}", rebind.simple()), end);
    live(bound, subscription(bound).as_str(), end);
    pays(&provider, rebind, end);
    pays(&provider, bound, end);
    let before = (snapshot(rebind), snapshot(bound));

    let report = reconcile
        .reconcile_for(&handles, since(), &[rebind, bound])
        .await;
    assert_eq!(report.ending, Ending::Reconciled, "{report:?}");
    assert_eq!(report.counts.checkouts, 1, "only the bound one closes");
    assert_eq!(snapshot(rebind), before.0, "no rebind, A stays expired");
    let closed = snapshot(bound);
    let (was, now): (Vec<&str>, Vec<&str>) =
        (before.1.split(';').collect(), closed.split(';').collect());
    assert!(now[0].starts_with("completed,true,"), "{closed}");
    assert_eq!(now[1..], was[1..], "closed without a write: {closed}");
}

/// The provider answers a checkout with a subscription another organization
/// holds: nothing is written for either, and the checkout stays pending.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn billing_reconcile_checkout_refuses_a_reference_of_another_organization() {
    let provider = TestProvider::default();
    let handles = [ProviderHandle {
        name: PROVIDER,
        adapter: &provider,
    }];
    let reconcile = PgReconcile::new(&settings("cp_api")).expect("reconcile");
    let (holder, claimant) = (
        checkout("sweep-holder", "pending"),
        checkout("sweep-claimant", "pending"),
    );
    let shared = subscription(holder);
    let end = period_end();
    live(holder, shared.as_str(), end);
    provider.checkouts.lock().expect("checkouts").insert(
        session(claimant),
        ProviderCheckout::Completed {
            subscription_ref: shared,
            plan_id: "paid_1m".into(),
            current_period_end: end,
        },
    );
    let before = (snapshot(holder), snapshot(claimant));

    let report = reconcile
        .reconcile_for(&handles, since(), &[claimant])
        .await;
    assert_eq!(
        (report.ending, report.counts.checkouts),
        (Ending::Reconciled, 0)
    );
    assert_eq!((snapshot(holder), snapshot(claimant)), before);
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);
impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("logs").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// An unanswered provider: no checkout written, the pass's ending is the
/// subscriptions', and the log has one warning and no error.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn billing_reconcile_leaves_checkouts_when_provider_unavailable() {
    let provider = TestProvider::default();
    let handles = [ProviderHandle {
        name: PROVIDER,
        adapter: &provider,
    }];
    let reconcile = PgReconcile::new(&settings("cp_api")).expect("reconcile");
    let (paid, down) = (
        checkout("unanswered-paid", "pending"),
        checkout("unanswered-down", "pending"),
    );
    pays(&provider, paid, period_end());
    provider.down.lock().expect("down").insert(session(down));
    let before = (snapshot(paid), snapshot(down));

    let captured = Captured::default();
    let sink = captured.clone();
    let subscriber = metrilark_core::telemetry::subscriber(
        metrilark_core::telemetry::LogFormat::Json,
        Some("info"),
        move || sink.clone(),
    )
    .expect("subscriber");
    let report = {
        let _subscriber = tracing::subscriber::set_default(subscriber);
        reconcile
            .reconcile_for(&handles, since(), &[paid, down])
            .await
    };
    assert_eq!(
        (report.ending, report.counts.checkouts),
        (Ending::Reconciled, 0)
    );
    assert_eq!((snapshot(paid), snapshot(down)), before, "nothing written");
    let logs = String::from_utf8(captured.0.lock().expect("logs").clone()).expect("utf-8");
    let events: Vec<serde_json::Value> = logs
        .lines()
        .map(|line| serde_json::from_str(line).expect("json log"))
        .collect();
    assert!(
        events
            .iter()
            .any(|e| e["code"] == "billing_reconcile_checkout_unavailable" && e["level"] == "WARN"),
        "{logs}"
    );
    assert!(!events.iter().any(|e| e["level"] == "ERROR"), "{logs}");

    provider.down.lock().expect("down").remove(&session(down));
    provider
        .checkouts
        .lock()
        .expect("checkouts")
        .insert(session(down), ProviderCheckout::Expired);
    let report = reconcile
        .reconcile_for(&handles, since(), &[paid, down])
        .await;
    assert_eq!(report.counts.checkouts, 2, "the next pass writes both");
    assert!(
        snapshot(down).starts_with("expired,true,"),
        "{}",
        snapshot(down)
    );
}
