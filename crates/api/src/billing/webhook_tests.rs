//! `receiveBillingWebhook` over HTTP against the task PostgreSQL (4-04 S6).
//! A test provider stands in for `fake`: its signature is a timestamp plus a
//! fixed token, so these tests exercise the route, the inbox and the apply
//! transaction; the fake adapter's HMAC has its own tests (S5).
use super::Providers;
use crate::http;
use crate::tenancy::usage_fixture::{app, member, organization, psql};
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use chrono::{DateTime, Duration, Utc};
use metrilark_billing::adapter::{
    AdapterError, AdapterFuture, ChangeTiming, CheckoutSession, ProviderAdapter,
    ProviderSubscription, WebhookRejected,
};
use metrilark_billing::webhook::{EventId, ProviderRef, ProviderState, WebhookEvent};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
use uuid::Uuid;

const PROVIDER: &str = "test";
const HEADER: &str = "Test-Signature";
const WINDOW_SECONDS: i64 = 300;

#[derive(Debug, Default)]
struct TestProvider {
    present: Mutex<Option<ProviderSubscription>>,
}

fn down<'a, T: Send + 'a>() -> AdapterFuture<'a, T> {
    Box::pin(async { Err(AdapterError::Unavailable) })
}

impl ProviderAdapter for TestProvider {
    fn create_checkout<'a>(&'a self, _: Uuid, _: &'a str) -> AdapterFuture<'a, CheckoutSession> {
        down()
    }
    fn revoke_checkout<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        down()
    }
    fn change_plan<'a>(
        &'a self,
        _: &'a ProviderRef,
        _: &'a str,
        _: ChangeTiming,
    ) -> AdapterFuture<'a, ()> {
        down()
    }
    fn cancel_at_period_end<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        down()
    }
    fn cancel_now<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        down()
    }
    fn resume<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        down()
    }
    fn fetch_subscription<'a>(
        &'a self,
        _: &'a ProviderRef,
    ) -> AdapterFuture<'a, ProviderSubscription> {
        let present = self.present.lock().expect("present").clone();
        Box::pin(async move { present.ok_or(AdapterError::Unavailable) })
    }
    fn signature_header(&self) -> &'static str {
        HEADER
    }
    fn verify_webhook(
        &self,
        signature: Option<&str>,
        body: &[u8],
        now: DateTime<Utc>,
    ) -> Result<WebhookEvent, WebhookRejected> {
        let (at, token) = signature
            .and_then(|value| value.split_once(','))
            .ok_or(WebhookRejected::Unauthorized)?;
        let at: i64 = at.parse().map_err(|_| WebhookRejected::Unauthorized)?;
        if token != "valid" || (now.timestamp() - at).abs() > WINDOW_SECONDS {
            return Err(WebhookRejected::Unauthorized);
        }
        WebhookEvent::parse(body).map_err(|malformed| WebhookRejected::Malformed(malformed.0))
    }
}

struct Stand {
    router: axum::Router,
    provider: Arc<TestProvider>,
}

fn stand() -> Stand {
    let provider = Arc::new(TestProvider::default());
    let adapter: Arc<dyn ProviderAdapter> = provider.clone();
    let app = http::App {
        billing: Providers::with(vec![(PROVIDER, adapter)]),
        ..app()
    };
    Stand {
        router: http::router(app).0,
        provider,
    }
}

fn signed() -> String {
    format!("{},valid", Utc::now().timestamp())
}

fn event(id: &str, kind: &str, created: DateTime<Utc>, data: Value) -> Vec<u8> {
    serde_json::to_vec(
        &json!({"id": id, "type": kind, "created": created.timestamp(), "data": data}),
    )
    .expect("event")
}

async fn post(
    router: &axum::Router,
    provider: &str,
    headers: &[(&str, String)],
    body: Vec<u8>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/billing/webhooks/{provider}"));
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::from(body)).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 16).await.expect("body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn deliver(stand: &Stand, body: Vec<u8>) -> StatusCode {
    let headers = [
        ("content-type", "application/json".to_owned()),
        (HEADER, signed()),
    ];
    post(&stand.router, PROVIDER, &headers, body).await.0
}

fn unique(label: &str) -> String {
    format!("{label}_{}", Uuid::new_v4().simple())
}

/// An organization with a pending checkout of `paid_1m` under `checkout_ref`.
fn pending_checkout(checkout_ref: &str) -> Uuid {
    let app = app();
    let owner = member(&app, "webhook");
    let org = organization(&owner, None);
    psql(
        "postgres",
        &[("org", org.to_string()), ("ref", checkout_ref.to_owned())],
        "INSERT INTO public.checkout (organization_id,plan_id,provider,provider_session_ref,url,expires_at)
         VALUES (:'org','paid_1m','test',:'ref','https://provider.test/checkout/x',now()+interval '1 hour');
         UPDATE public.organization SET unpaid_since=now()-interval '2 days' WHERE id=:'org';",
    );
    org
}

fn row(org: Uuid, select: &str) -> String {
    psql(
        "postgres",
        &[("org", org.to_string())],
        &format!(
            "SELECT 'out|' || ({select}) FROM public.subscription s WHERE s.organization_id=:'org';"
        ),
    )
    .get("out")
    .cloned()
    .unwrap_or_default()
}

fn completed(checkout_ref: &str, subscription_ref: &str, created: DateTime<Utc>) -> Vec<u8> {
    completed_as(checkout_ref, subscription_ref, "paid_1m", created)
}

fn completed_as(
    checkout_ref: &str,
    subscription_ref: &str,
    plan_id: &str,
    created: DateTime<Utc>,
) -> Vec<u8> {
    event(
        &unique("evt"),
        "checkout.completed",
        created,
        json!({"checkout_ref": checkout_ref, "subscription_ref": subscription_ref,
               "plan_id": plan_id, "current_period_end": Utc::now() + Duration::days(30)}),
    )
}

/// The checkout's state, the subscription row (or `-`) and the version count.
fn billing(org: Uuid, checkout_ref: &str) -> String {
    psql(
        "postgres",
        &[("org", org.to_string()), ("ref", checkout_ref.to_owned())],
        "SELECT 'out|' || concat_ws(';',
           (SELECT state FROM public.checkout WHERE provider_session_ref=:'ref'),
           coalesce((SELECT plan_id || ',' || provider_ref || ',' || updated_at::text FROM public.subscription WHERE organization_id=:'org'),'-'),
           (SELECT count(*) FROM public.plan_version WHERE organization_id=:'org'));",
    )["out"]
        .clone()
}

fn updated(subscription_ref: &str, state: &str, created: DateTime<Utc>) -> Vec<u8> {
    event(
        &unique("evt"),
        "subscription.updated",
        created,
        json!({"subscription_ref": subscription_ref, "state": state, "plan_id": "paid_1m",
               "current_period_end": Utc::now() + Duration::days(30), "cancel_at_period_end": false}),
    )
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn webhook_replay_reorder_loss() {
    let stand = stand();
    let (checkout_ref, subscription_ref) = (unique("cs"), unique("sub"));
    let org = pending_checkout(&checkout_ref);
    let now = Utc::now();
    // `active` before `checkout.completed`: no row carries the reference yet.
    let early = updated(&subscription_ref, "active", now - Duration::seconds(5));
    assert_eq!(deliver(&stand, early).await, StatusCode::OK);
    let pay = completed(
        &checkout_ref,
        &subscription_ref,
        now - Duration::seconds(10),
    );
    assert_eq!(deliver(&stand, pay.clone()).await, StatusCode::OK);
    assert_eq!(row(org, "s.state || ',' || s.plan_id"), "active,paid_1m");
    // A replay of the same id is one operation: nothing moves.
    let before = row(org, "s.updated_at::text");
    assert_eq!(deliver(&stand, pay).await, StatusCode::OK);
    assert_eq!(row(org, "s.updated_at::text"), before);
    let rows = psql(
        "postgres",
        &[("org", org.to_string()), ("ref", checkout_ref.clone())],
        "SELECT 'checkout|' || state || ',' || (url IS NULL) FROM public.checkout WHERE provider_session_ref=:'ref';
         SELECT 'unpaid|' || (unpaid_since IS NULL) FROM public.organization WHERE id=:'org';
         SELECT 'versions|' || count(*) FROM public.plan_version WHERE organization_id=:'org';",
    );
    assert_eq!(rows["checkout"], "completed,true");
    assert_eq!(rows["unpaid"], "true");
    assert_eq!(rows["versions"], "1");
    // A late `past_due` older than the row: the provider's state wins.
    *stand.provider.present.lock().expect("present") = Some(ProviderSubscription {
        subscription_ref: ProviderRef::try_from(subscription_ref.clone()).expect("ref"),
        state: ProviderState::Active,
        plan_id: "paid_1m".into(),
        current_period_end: Some(now + Duration::days(30)),
        cancel_at_period_end: false,
        canceled_at: None,
        scheduled_plan_id: None,
    });
    let late = updated(&subscription_ref, "past_due", now - Duration::seconds(60));
    assert_eq!(deliver(&stand, late).await, StatusCode::OK);
    assert_eq!(
        row(org, "s.state || ',' || (s.past_due_since IS NULL)"),
        "active,true"
    );
}

/// A first paid version (no trial version before it) takes effect in the hour
/// of the payment; the hour of a later upgrade stays the next one.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn first_paid_version_starts_in_the_current_hour() {
    let stand = stand();
    let (checkout_ref, subscription_ref) = (unique("cs"), unique("sub"));
    let org = pending_checkout(&checkout_ref);
    let pay = completed(&checkout_ref, &subscription_ref, Utc::now());
    assert_eq!(deliver(&stand, pay).await, StatusCode::OK);
    let rows = psql(
        "postgres",
        &[("org", org.to_string())],
        "SELECT 'first|' || version || ',' || (effective_from = date_trunc('hour',created_at,'UTC')) || ',' || (limits_effective_at = created_at) FROM public.plan_version WHERE organization_id=:'org';
         SELECT 'window|' || (window_start IS NOT NULL) FROM public.organization_plan_view WHERE organization_id=:'org' AND version=1;",
    );
    assert_eq!(rows["first"], "1,true,true");
    assert_eq!(rows["window"], "true");
}

/// A second signed `checkout.completed` under a new event id for a checkout
/// already completed: 200 (no provider retry), recorded, and the
/// subscription keeps its reference and plan (live finding FAIL-1).
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn completed_checkout_does_not_rebind_subscription() {
    let stand = stand();
    let (checkout_ref, subscription_ref) = (unique("cs"), unique("sub"));
    let org = pending_checkout(&checkout_ref);
    let pay = completed(&checkout_ref, &subscription_ref, Utc::now());
    assert_eq!(deliver(&stand, pay).await, StatusCode::OK);
    let paid = billing(org, &checkout_ref);
    assert!(
        paid.starts_with(&format!("completed;paid_1m,{subscription_ref},")),
        "{paid}"
    );
    // Another reference, then the same reference under another plan.
    for (subscription, plan) in [
        (unique("sub"), "paid_1m"),
        (subscription_ref.clone(), "paid_5m"),
    ] {
        let rebind = completed_as(&checkout_ref, &subscription, plan, Utc::now());
        let id = event_id(&rebind);
        assert_eq!(deliver(&stand, rebind).await, StatusCode::OK);
        assert_eq!(billing(org, &checkout_ref), paid, "{plan}");
        assert!(is_processed(&id), "the refused event is recorded");
    }
    // The same binding under a new event id (a late echo): recorded, no write.
    let echo = completed(&checkout_ref, &subscription_ref, Utc::now());
    let id = event_id(&echo);
    assert_eq!(deliver(&stand, echo).await, StatusCode::OK);
    assert_eq!(billing(org, &checkout_ref), paid);
    assert!(is_processed(&id));
}

fn event_id(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body).expect("event")["id"]
        .as_str()
        .expect("id")
        .to_owned()
}

fn is_processed(id: &str) -> bool {
    psql(
        "postgres",
        &[("id", id.to_owned())],
        "SELECT 'out|' || (processed_at IS NOT NULL) FROM public.webhook_inbox WHERE provider='test' AND provider_event_id=:'id';",
    )["out"]
        == "true"
}

/// A checkout our timer expired, then paid at the provider: the late
/// completion still closes it and binds the subscription (apply.rs accepts
/// `pending` and `expired`).
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn completion_of_a_timer_expired_checkout_binds() {
    let stand = stand();
    let (checkout_ref, subscription_ref) = (unique("cs"), unique("sub"));
    let org = pending_checkout(&checkout_ref);
    psql(
        "postgres",
        &[("ref", checkout_ref.clone())],
        "UPDATE public.checkout SET state='expired',url=NULL,terminal_at=now() WHERE provider_session_ref=:'ref';",
    );
    let pay = completed(&checkout_ref, &subscription_ref, Utc::now());
    assert_eq!(deliver(&stand, pay).await, StatusCode::OK);
    let paid = billing(org, &checkout_ref);
    assert!(
        paid.starts_with(&format!("completed;paid_1m,{subscription_ref},")),
        "{paid}"
    );
    assert!(paid.ends_with(";1"), "one version: {paid}");
}

/// A signed `checkout.completed` for one organization's pending checkout
/// naming another organization's subscription: 200, nothing bound, the
/// checkout stays pending (live finding FAIL-2).
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn subscription_ref_of_another_organization_is_not_bound() {
    let stand = stand();
    let (owner_ref, other_ref, subscription_ref) = (unique("cs"), unique("cs"), unique("sub"));
    let owner = pending_checkout(&owner_ref);
    let other = pending_checkout(&other_ref);
    let pay = completed(&owner_ref, &subscription_ref, Utc::now());
    assert_eq!(deliver(&stand, pay).await, StatusCode::OK);
    let (owner_before, other_before) = (billing(owner, &owner_ref), billing(other, &other_ref));
    assert!(
        owner_before.starts_with("completed;paid_1m,"),
        "{owner_before}"
    );
    assert!(other_before.starts_with("pending;-;"), "{other_before}");
    let shared = completed(&other_ref, &subscription_ref, Utc::now());
    assert_eq!(deliver(&stand, shared).await, StatusCode::OK);
    assert_eq!(billing(owner, &owner_ref), owner_before);
    assert_eq!(billing(other, &other_ref), other_before);
}

/// Cancels the organization's subscription and opens a second checkout. The
/// cancel is stamped 30 s back: event `created` has whole seconds, so a
/// completion sent in the same second as a cancel stamped `now()` would be
/// older than the row and take the stale path (a provider read this stand
/// does not answer). The stale event of these tests (60 s back) stays older.
const CANCELED_BEFORE_THE_NEXT_COMPLETION: &str = "UPDATE public.subscription SET state='canceled',canceled_at=now()-interval '30 seconds',updated_at=now()-interval '30 seconds' WHERE organization_id=:'org';
         INSERT INTO public.checkout (organization_id,plan_id,provider,provider_session_ref,url,expires_at)
         VALUES (:'org','paid_1m','test',:'ref','https://provider.test/checkout/y',now()+interval '1 hour');";

/// A re-subscription after a cancel: a stale `checkout.completed` whose
/// provider read failed (503) closes its checkout and binds nothing. A
/// completion under a NEW event id must still bind it, exactly once; the
/// unprocessed first event is then an echo, and a completion naming yet
/// another reference is refused.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn closed_checkout_without_binding_still_binds_once() {
    let stand = stand();
    let (first_ref, first_sub) = (unique("cs"), unique("sub"));
    let org = pending_checkout(&first_ref);
    let now = Utc::now();
    assert_eq!(
        deliver(&stand, completed(&first_ref, &first_sub, now)).await,
        StatusCode::OK
    );
    let (second_ref, second_sub) = (unique("cs"), unique("sub"));
    psql(
        "postgres",
        &[("org", org.to_string()), ("ref", second_ref.clone())],
        CANCELED_BEFORE_THE_NEXT_COMPLETION,
    );
    let stale = completed(&second_ref, &second_sub, now - Duration::seconds(60));
    assert_eq!(
        deliver(&stand, stale.clone()).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let closed = billing(org, &second_ref);
    assert!(
        closed.starts_with(&format!("completed;paid_1m,{first_sub},")),
        "closed, nothing bound: {closed}"
    );
    let again = completed(&second_ref, &second_sub, Utc::now());
    assert_eq!(deliver(&stand, again).await, StatusCode::OK);
    let bound = billing(org, &second_ref);
    assert!(
        bound.starts_with(&format!("completed;paid_1m,{second_sub},")),
        "{bound}"
    );
    assert_eq!(row(org, "s.state"), "active");
    // The provider's retry of the first event finds the binding it names.
    assert_eq!(deliver(&stand, stale).await, StatusCode::OK);
    assert_eq!(billing(org, &second_ref), bound, "bound exactly once");
    let other = completed(&second_ref, &unique("sub"), Utc::now());
    assert_eq!(deliver(&stand, other).await, StatusCode::OK);
    assert_eq!(billing(org, &second_ref), bound, "a rebind is refused");
}

/// The stale path's second transaction checks the reference again under the
/// organization lock: bound meanwhile by another organization, the
/// provider's answer is not written and the event is recorded.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn stale_completion_rechecks_the_reference_before_writing() {
    let stand = stand();
    let (first_ref, first_sub) = (unique("cs"), unique("sub"));
    let org = pending_checkout(&first_ref);
    let now = Utc::now();
    assert_eq!(
        deliver(&stand, completed(&first_ref, &first_sub, now)).await,
        StatusCode::OK
    );
    let (second_ref, shared_sub) = (unique("cs"), unique("sub"));
    psql(
        "postgres",
        &[("org", org.to_string()), ("ref", second_ref.clone())],
        CANCELED_BEFORE_THE_NEXT_COMPLETION,
    );
    let stale = completed(&second_ref, &shared_sub, now - Duration::seconds(60));
    assert_eq!(
        deliver(&stand, stale.clone()).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    // Between the two tries another organization binds the same reference.
    let other_ref = unique("cs");
    let other = pending_checkout(&other_ref);
    assert_eq!(
        deliver(&stand, completed(&other_ref, &shared_sub, Utc::now())).await,
        StatusCode::OK
    );
    let before = billing(org, &second_ref);
    let snapshot = ProviderSubscription {
        subscription_ref: ProviderRef::try_from(shared_sub.clone()).expect("ref"),
        state: ProviderState::Active,
        plan_id: "paid_1m".into(),
        current_period_end: Some(now + Duration::days(30)),
        cancel_at_period_end: false,
        canceled_at: None,
        scheduled_plan_id: None,
    };
    // The second transaction of the first try, as `webhook::receive` runs it
    // once the provider answered (the bind above happened in between).
    let id = event_id(&stale);
    let event = EventId::try_from(id.clone()).expect("event id");
    app()
        .tenancy
        .apply_provider_state(PROVIDER, &event, org, &snapshot)
        .await
        .expect("recorded");
    assert_eq!(billing(org, &second_ref), before);
    assert!(is_processed(&id));
    assert!(billing(other, &other_ref).contains(&shared_sub));
}

/// The stale path's second transaction does not replace a live binding the
/// organization got between the two transactions with the snapshot of the
/// stale event's own reference.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn stale_completion_does_not_replace_a_binding_made_meanwhile() {
    let stand = stand();
    let (first_ref, first_sub) = (unique("cs"), unique("sub"));
    let org = pending_checkout(&first_ref);
    let now = Utc::now();
    assert_eq!(
        deliver(&stand, completed(&first_ref, &first_sub, now)).await,
        StatusCode::OK
    );
    let (second_ref, stale_sub, live_sub) = (unique("cs"), unique("sub"), unique("sub"));
    psql(
        "postgres",
        &[("org", org.to_string()), ("ref", second_ref.clone())],
        CANCELED_BEFORE_THE_NEXT_COMPLETION,
    );
    let stale = completed(&second_ref, &stale_sub, now - Duration::seconds(60));
    assert_eq!(
        deliver(&stand, stale.clone()).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    // Between the two transactions a completion binds another subscription.
    assert_eq!(
        deliver(&stand, completed(&second_ref, &live_sub, Utc::now())).await,
        StatusCode::OK
    );
    let bound = billing(org, &second_ref);
    assert!(bound.contains(&live_sub), "{bound}");
    let snapshot = ProviderSubscription {
        subscription_ref: ProviderRef::try_from(stale_sub.clone()).expect("ref"),
        state: ProviderState::Active,
        plan_id: "paid_5m".into(),
        current_period_end: Some(now + Duration::days(30)),
        cancel_at_period_end: false,
        canceled_at: None,
        scheduled_plan_id: None,
    };
    let id = event_id(&stale);
    let event = EventId::try_from(id.clone()).expect("event id");
    app()
        .tenancy
        .apply_provider_state(PROVIDER, &event, org, &snapshot)
        .await
        .expect("recorded");
    assert_eq!(billing(org, &second_ref), bound);
    assert!(is_processed(&id));
}

/// A lost webhook (4-04 S12): the reconciliation sets the provider's state
/// in one pass, plan version included, and a second pass changes nothing.
mod webhook_replay_reorder_loss {
    use super::{PROVIDER, completed, deliver, pending_checkout, row, stand, unique};
    use crate::tenancy::usage_fixture::psql;
    use crate::tenancy::usage_fixture::settings;
    use axum::http::StatusCode;
    use chrono::{DateTime, Duration, Utc};
    use metrilark_billing::adapter::ProviderSubscription;
    use metrilark_billing::reconcile::Ending;
    use metrilark_billing::webhook::{ProviderRef, ProviderState};
    use metrilark_storage::billing::{PgReconcile, ProviderHandle};

    #[tokio::test]
    #[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
    async fn lost_webhook_reconciled_in_one_pass() {
        let stand = stand();
        let (checkout_ref, subscription_ref) = (unique("cs"), unique("sub"));
        let org = pending_checkout(&checkout_ref);
        let now = Utc::now();
        let pay = completed(&checkout_ref, &subscription_ref, now);
        assert_eq!(deliver(&stand, pay).await, StatusCode::OK);
        assert_eq!(row(org, "s.state || ',' || s.plan_id"), "active,paid_1m");
        // The owner moved up to paid_5m, the renewal then failed and a
        // cancel at period end was set: none of the webhooks arrived.
        let end = DateTime::from_timestamp((now + Duration::days(30)).timestamp(), 0)
            .expect("period end");
        *stand.provider.present.lock().expect("present") = Some(ProviderSubscription {
            subscription_ref: ProviderRef::try_from(subscription_ref.clone()).expect("ref"),
            state: ProviderState::PastDue,
            plan_id: "paid_5m".into(),
            current_period_end: Some(end),
            cancel_at_period_end: true,
            canceled_at: None,
            scheduled_plan_id: None,
        });
        let reconcile = PgReconcile::new(&settings("cp_api")).expect("reconcile");
        let handles = [ProviderHandle {
            name: PROVIDER,
            adapter: stand.provider.as_ref(),
        }];
        let since = now - Duration::hours(1);
        let report = reconcile.reconcile_for(&handles, since, &[org]).await;
        assert_eq!(
            (report.ending, report.counts.changed),
            (Ending::Reconciled, 1)
        );
        let expected = format!("past_due,paid_5m,true,true,{}", end.timestamp());
        let select = "s.state || ',' || s.plan_id || ',' || (s.past_due_since IS NOT NULL) || ',' || s.cancel_at_period_end || ',' || extract(epoch FROM s.current_period_end)::bigint";
        assert_eq!(row(org, select), expected);
        let versions = psql(
            "postgres",
            &[("org", org.to_string())],
            "SELECT 'latest|' || plan_id FROM public.plan_version WHERE organization_id=:'org' ORDER BY version DESC LIMIT 1;",
        );
        assert_eq!(versions["latest"], "paid_5m");
        // An upgrade over an existing version keeps the next-hour rule.
        let upgrade = psql(
            "postgres",
            &[("org", org.to_string())],
            "SELECT 'upgrade|' || (effective_from = date_trunc('hour',effective_from,'UTC') AND effective_from >= created_at + interval '60 seconds' AND effective_from <= created_at + interval '61 minutes') FROM public.plan_version WHERE organization_id=:'org' AND version=2;",
        );
        assert_eq!(upgrade["upgrade"], "true");
        let before = row(org, "s.updated_at::text");
        let again = reconcile.reconcile_for(&handles, since, &[org]).await;
        assert_eq!(
            (again.ending, again.counts.unchanged),
            (Ending::Reconciled, 1)
        );
        assert_eq!(row(org, "s.updated_at::text"), before);
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn webhook_rejects_bad_signature_and_stale_timestamp_401() {
    let stand = stand();
    let body = event(&unique("evt"), "test.unknown", Utc::now(), json!({}));
    let stale = format!("{},valid", (Utc::now() - Duration::minutes(6)).timestamp());
    let json_type = ("content-type", "application/json".to_owned());
    let mut answers = Vec::new();
    for signature in [None, Some("0,forged".to_owned()), Some(stale)] {
        let mut headers = vec![json_type.clone()];
        headers.extend(signature.map(|value| (HEADER, value)));
        answers.push(post(&stand.router, PROVIDER, &headers, body.clone()).await);
    }
    for (status, error) in &answers {
        assert_eq!(*status, StatusCode::UNAUTHORIZED, "{error}");
        assert_eq!(error["code"], "unauthorized");
    }
    let (status, _) = post(
        &stand.router,
        "nope",
        &[json_type, (HEADER, signed())],
        body,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn webhook_body_over_64k_413() {
    let stand = stand();
    let body = vec![b' '; metrilark_billing::limits::WEBHOOK_BODY_MAX_BYTES + 1];
    let headers = [
        ("content-type", "application/json".to_owned()),
        (HEADER, signed()),
    ];
    let (status, error) = post(&stand.router, PROVIDER, &headers, body).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{error}");
    assert_eq!(error["code"], "payload_too_large");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn webhook_non_json_415() {
    let stand = stand();
    let body = event(&unique("evt"), "test.unknown", Utc::now(), json!({}));
    let headers = [
        ("content-type", "text/plain".to_owned()),
        (HEADER, signed()),
    ];
    let (status, error) = post(&stand.router, PROVIDER, &headers, body).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{error}");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn webhook_unknown_type_200_noop() {
    let stand = stand();
    let id = unique("evt");
    let body = event(&id, "invoice.created", Utc::now(), json!({"anything": 1}));
    assert_eq!(deliver(&stand, body.clone()).await, StatusCode::OK);
    assert_eq!(deliver(&stand, body).await, StatusCode::OK);
    let rows = psql(
        "postgres",
        &[("id", id)],
        "SELECT 'inbox|' || count(*) || ',' || bool_and(processed_at IS NOT NULL) || ',' || bool_and(octet_length(payload_hash)=32)
         FROM public.webhook_inbox WHERE provider='test' AND provider_event_id=:'id';",
    );
    assert_eq!(rows["inbox"], "1,true,true");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn webhook_cookie_ignored_without_signature_401() {
    let stand = stand();
    let owner = member(&app(), "cookie");
    let body = event(&unique("evt"), "invoice.created", Utc::now(), json!({}));
    // A live browser session with its valid CSRF token is no provider signature.
    let headers = [
        ("content-type", "application/json".to_owned()),
        ("cookie", owner.cookie.clone()),
        ("origin", "https://app.metrilark.test".to_owned()),
        ("x-csrf-token", owner.csrf.clone()),
    ];
    let (status, error) = post(&stand.router, PROVIDER, &headers, body).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{error}");
    assert_eq!(error["code"], "unauthorized");
}

/// A `cancel_scheduled` echo keeps the deletion job's flag; `resumed` clears
/// it (ADR-0007 п. 6) together with `cancel_at_period_end`.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn subscription_resumed_flag_cases() {
    let stand = stand();
    let (checkout_ref, subscription_ref) = (unique("cs"), unique("sub"));
    let org = pending_checkout(&checkout_ref);
    let pay = completed(
        &checkout_ref,
        &subscription_ref,
        Utc::now() - Duration::seconds(30),
    );
    assert_eq!(deliver(&stand, pay).await, StatusCode::OK);
    psql(
        "postgres",
        &[("org", org.to_string())],
        "UPDATE public.organization SET lifecycle_state='deleting.scheduled' WHERE id=:'org';
         INSERT INTO public.deletion_job (organization_id,kind,state,lifecycle_seq,requested_at,purge_after,subscription_cancel_by_deletion)
         VALUES (:'org','organization','deleting.scheduled',1,now(),now()+interval '7 days',true);",
    );
    let flag = || {
        psql(
            "postgres",
            &[("org", org.to_string())],
            "SELECT 'flag|' || subscription_cancel_by_deletion FROM public.deletion_job WHERE organization_id=:'org';",
        )["flag"]
            .clone()
    };
    let period_end = Utc::now() + Duration::days(30);
    let echo = event(
        &unique("evt"),
        "subscription.cancel_scheduled",
        Utc::now() + Duration::seconds(1),
        json!({"subscription_ref": subscription_ref, "current_period_end": period_end}),
    );
    assert_eq!(deliver(&stand, echo).await, StatusCode::OK);
    assert_eq!(
        (flag(), row(org, "s.cancel_at_period_end::text")),
        ("true".into(), "true".into())
    );
    let resumed = event(
        &unique("evt"),
        "subscription.resumed",
        Utc::now() + Duration::seconds(2),
        json!({"subscription_ref": subscription_ref, "current_period_end": period_end}),
    );
    assert_eq!(deliver(&stand, resumed).await, StatusCode::OK);
    assert_eq!(
        (flag(), row(org, "s.cancel_at_period_end::text")),
        ("false".into(), "false".into())
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn active_clears_past_due_since() {
    let stand = stand();
    let (checkout_ref, subscription_ref) = (unique("cs"), unique("sub"));
    let org = pending_checkout(&checkout_ref);
    let start = Utc::now() - Duration::seconds(30);
    assert_eq!(
        deliver(&stand, completed(&checkout_ref, &subscription_ref, start)).await,
        StatusCode::OK
    );
    let due = updated(
        &subscription_ref,
        "past_due",
        Utc::now() + Duration::seconds(1),
    );
    assert_eq!(deliver(&stand, due).await, StatusCode::OK);
    assert_eq!(
        row(org, "s.state || ',' || (s.past_due_since IS NOT NULL)"),
        "past_due,true"
    );
    let paid = updated(
        &subscription_ref,
        "active",
        Utc::now() + Duration::seconds(3),
    );
    assert_eq!(deliver(&stand, paid).await, StatusCode::OK);
    assert_eq!(
        row(org, "s.state || ',' || (s.past_due_since IS NULL)"),
        "active,true"
    );
}
