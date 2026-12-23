//! `createCheckout` over HTTP against the task PostgreSQL (4-04 S8): the
//! seven situations of the contract, the payment budget, `Idempotency-Key`
//! and the build without providers. A test provider stands in for `fake`:
//! it counts calls, can be down and can be slow.
use super::Providers;
use crate::http;
use crate::tenancy::usage_fixture::{Member, app, get, member, organization, psql};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode},
};
use chrono::{DateTime, Duration, Utc};
use metrilark_billing::adapter::{
    AdapterError, AdapterFuture, ChangeTiming, CheckoutSession, ProviderAdapter,
    ProviderSubscription, WebhookRejected,
};
use metrilark_billing::webhook::{ProviderRef, WebhookEvent};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
use uuid::Uuid;

const PROVIDER: &str = "test";

#[derive(Debug, Default)]
struct TestProvider {
    down: AtomicBool,
    revoke_down: AtomicBool,
    creates: AtomicUsize,
    revoked: Mutex<Vec<String>>,
    /// The checkout id the API handed over last.
    last_id: Mutex<Option<Uuid>>,
    /// End of a new session, from its creation; none = no provider limit.
    session_ttl: Mutex<Option<Duration>>,
    delay_ms: AtomicUsize,
}

fn down<'a, T: Send + 'a>() -> AdapterFuture<'a, T> {
    Box::pin(async { Err(AdapterError::Unavailable) })
}

impl ProviderAdapter for TestProvider {
    fn create_checkout<'a>(&'a self, id: Uuid, _: &'a str) -> AdapterFuture<'a, CheckoutSession> {
        Box::pin(async move {
            let delay = self.delay_ms.load(Ordering::SeqCst) as u64;
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            self.creates.fetch_add(1, Ordering::SeqCst);
            if self.down.load(Ordering::SeqCst) {
                return Err(AdapterError::Unavailable);
            }
            *self.last_id.lock().expect("last id") = Some(id);
            let session_ref = format!("cs_{}", id.simple());
            let ttl = *self.session_ttl.lock().expect("ttl");
            Ok(CheckoutSession {
                url: format!("https://provider.test/checkout/{session_ref}"),
                session_ref: ProviderRef::try_from(session_ref).expect("ref"),
                expires_at: ttl.map(|ttl| Utc::now() + ttl),
            })
        })
    }
    fn revoke_checkout<'a>(&'a self, session: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        Box::pin(async move {
            if self.down.load(Ordering::SeqCst) || self.revoke_down.load(Ordering::SeqCst) {
                return Err(AdapterError::Unavailable);
            }
            self.revoked
                .lock()
                .expect("revoked")
                .push(session.as_str().to_owned());
            Ok(())
        })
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
        down()
    }
    fn signature_header(&self) -> &'static str {
        "Test-Signature"
    }
    fn verify_webhook(
        &self,
        _: Option<&str>,
        _: &[u8],
        _: DateTime<Utc>,
    ) -> Result<WebhookEvent, WebhookRejected> {
        Err(WebhookRejected::Unauthorized)
    }
}

impl TestProvider {
    fn creates(&self) -> usize {
        self.creates.load(Ordering::SeqCst)
    }
}

/// A router over the task database with `provider` as the only provider;
/// a new stand is a restarted API.
fn stand(provider: &Arc<TestProvider>) -> (http::App, axum::Router) {
    let adapter: Arc<dyn ProviderAdapter> = provider.clone();
    let app = http::App {
        billing: Providers::with(vec![(PROVIDER, adapter)]),
        ..app()
    };
    let router = http::router(app.clone()).0;
    (app, router)
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

fn checkout_path(org: Uuid) -> String {
    format!(
        "/api/v1/orgs/{}/subscription/checkout",
        crate::dto::typeid("org", org)
    )
}

async fn post(
    router: &axum::Router,
    caller: &Member,
    org: Uuid,
    plan: &str,
    key: Option<&str>,
) -> Answer {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(checkout_path(org))
        .header("cookie", &caller.cookie)
        .header("origin", "http://127.0.0.1")
        .header("x-csrf-token", &caller.csrf)
        .header("content-type", "application/json");
    if let Some(key) = key {
        request = request.header("idempotency-key", key);
    }
    let body = Body::from(json!({ "plan_id": plan }).to_string());
    let response = router
        .clone()
        .oneshot(request.body(body).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1 << 16).await.expect("body");
    Answer {
        status,
        headers,
        body: serde_json::from_slice(&bytes).expect("JSON body"),
    }
}

/// A fresh key for one intent.
async fn create(router: &axum::Router, caller: &Member, org: Uuid, plan: &str) -> Answer {
    let key = Uuid::new_v4().to_string();
    post(router, caller, org, plan, Some(&key)).await
}

fn retry_after(answer: &Answer) -> u64 {
    answer.headers["retry-after"]
        .to_str()
        .expect("text")
        .parse()
        .expect("seconds")
}

fn scalar(org: Uuid, select: &str) -> String {
    psql(
        "postgres",
        &[("org", org.to_string())],
        &format!("SELECT 'out|' || ({select});"),
    )
    .get("out")
    .cloned()
    .unwrap_or_default()
}

fn spent(org: Uuid) -> String {
    scalar(
        org,
        "SELECT count(*) FROM public.billing_rate WHERE organization_id=:'org' AND kind='mutation'",
    )
}

fn pending(org: Uuid) -> String {
    scalar(
        org,
        "SELECT count(*) FROM public.checkout WHERE organization_id=:'org' AND state='pending'",
    )
}

fn owned_org(app: &http::App, label: &str) -> (Member, Uuid) {
    let owner = member(app, label);
    let org = organization(&owner, None);
    (owner, org)
}

fn subscribe(org: Uuid, state: &str) {
    psql(
        "postgres",
        &[("org", org.to_string()), ("state", state.to_owned())],
        "INSERT INTO public.subscription (organization_id,plan_id,state,past_due_since,canceled_at,current_period_end,provider,provider_ref)
         VALUES (:'org','paid_1m',:'state',
                 CASE WHEN :'state'='past_due' THEN now() END,
                 CASE WHEN :'state'='canceled' THEN now() END,
                 now()+interval '20 days','test','sub_' || replace(:'org','-',''))
         ON CONFLICT (organization_id) DO UPDATE SET state=EXCLUDED.state,
           past_due_since=EXCLUDED.past_due_since,canceled_at=EXCLUDED.canceled_at;",
    );
}

/// The restore pause of billing; removed again even when the test fails,
/// because the row is global to the shared test database.
struct BillingWritePause;
impl BillingWritePause {
    fn set() -> Self {
        psql(
            "postgres",
            &[],
            "INSERT INTO public.maintenance_pause (job,reason) VALUES ('billing_write','4-04 S8 test') ON CONFLICT DO NOTHING;",
        );
        Self
    }
}
impl Drop for BillingWritePause {
    fn drop(&mut self) {
        psql(
            "postgres",
            &[],
            "DELETE FROM public.maintenance_pause WHERE job='billing_write' AND reason='4-04 S8 test';",
        );
    }
}

/// A catalog row sold only on request (`self_serve = false`).
struct OnRequestPlan;
impl OnRequestPlan {
    const ID: &'static str = "billing-on-request";
    fn insert() -> Self {
        psql(
            "postgres",
            &[("plan", Self::ID.to_owned())],
            "INSERT INTO public.plan (id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve)
             VALUES (:'plan','On request',30000000,120,150,20000,3000000,false) ON CONFLICT (id) DO NOTHING;",
        );
        Self
    }
}
impl Drop for OnRequestPlan {
    fn drop(&mut self) {
        psql(
            "postgres",
            &[("plan", Self::ID.to_owned())],
            "DELETE FROM public.plan WHERE id=:'plan';",
        );
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn create_checkout_new_201() {
    let provider = Arc::new(TestProvider::default());
    *provider.session_ttl.lock().expect("ttl") = Some(Duration::minutes(30));
    let (app, router) = stand(&provider);
    let (owner, org) = owned_org(&app, "checkout-new");
    let answer = create(&router, &owner, org, "paid_1m").await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    let body = &answer.body;
    assert_eq!(
        (body["state"].as_str(), body["plan_id"].as_str()),
        (Some("pending"), Some("paid_1m"))
    );
    assert_eq!(body["error_code"], Value::Null);
    let id = provider
        .last_id
        .lock()
        .expect("id")
        .expect("provider saw the id");
    assert_eq!(body["id"], crate::dto::typeid("chk", id));
    assert!(
        body["url"]
            .as_str()
            .is_some_and(|url| url.starts_with("https://provider.test/checkout/cs_"))
    );
    // The provider's 30 min session is shorter than 24 h: it wins.
    let row = scalar(
        org,
        "SELECT provider || ',' || (provider_session_ref IS NOT NULL) || ',' || round(extract(epoch FROM expires_at-created_at) / 60)::int FROM public.checkout WHERE organization_id=:'org'",
    );
    assert_eq!(row, "test,true,30");
    assert_eq!(spent(org), "1");
    // No provider limit: the checkout lives 24 h.
    *provider.session_ttl.lock().expect("ttl") = None;
    let (owner, org) = owned_org(&app, "checkout-24h");
    assert_eq!(
        create(&router, &owner, org, "paid_5m").await.status,
        StatusCode::CREATED
    );
    let hours = scalar(
        org,
        "SELECT extract(epoch FROM expires_at-created_at)::int / 3600 FROM public.checkout WHERE organization_id=:'org'",
    );
    assert_eq!(hours, "24");
    // Neither another role nor another organization reaches the provider.
    let admin = member(&app, "checkout-admin");
    psql(
        "postgres",
        &[
            ("org", org.to_string()),
            ("user", admin.user_id.to_string()),
        ],
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES (:'org',:'user','admin');",
    );
    let refused = create(&router, &admin, org, "paid_1m").await;
    assert_eq!(
        (refused.status, refused.body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("insufficient_role"))
    );
    let foreign = create(&router, &owner, Uuid::new_v4(), "paid_1m").await;
    assert_eq!(
        (foreign.status, foreign.body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("not_member"))
    );
    assert_eq!(provider.creates(), 2);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn create_checkout_billing_restoring_503() {
    let provider = Arc::new(TestProvider::default());
    let (app, router) = stand(&provider);
    let (owner, org) = owned_org(&app, "checkout-restoring");
    let pause = BillingWritePause::set();
    // Before every other check, even the catalog one.
    let answer = create(&router, &owner, org, "internal").await;
    assert_eq!(
        answer.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        answer.body
    );
    assert_eq!(answer.body["code"], "billing_restoring");
    assert_eq!(retry_after(&answer), 120);
    // Billing read-only: the subscription still reads.
    let path = format!(
        "/api/v1/orgs/{}/subscription",
        crate::dto::typeid("org", org)
    );
    let (status, body) = get(&router, &owner, &path).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    drop(pause);
    assert_eq!((spent(org), provider.creates()), ("0".into(), 0));
    assert_eq!(
        create(&router, &owner, org, "paid_1m").await.status,
        StatusCode::CREATED
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn create_checkout_not_self_serve_422() {
    let provider = Arc::new(TestProvider::default());
    let (app, router) = stand(&provider);
    let (owner, org) = owned_org(&app, "checkout-catalog");
    // listPlans shows every row but `internal`: the plan leaves with the test.
    let _on_request = OnRequestPlan::insert();
    for plan in ["trial", "internal", OnRequestPlan::ID, "no-such-plan"] {
        let answer = create(&router, &owner, org, plan).await;
        assert_eq!(
            answer.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{plan}: {}",
            answer.body
        );
        assert_eq!(
            answer.body["details"],
            json!({"fields":[{"path":"/plan_id","code":"not_allowed"}]}),
            "{plan}"
        );
    }
    let long = "p".repeat(65);
    let answer = create(&router, &owner, org, &long).await;
    assert_eq!(answer.body["details"]["fields"][0]["code"], "too_long");
    assert_eq!((spent(org), provider.creates()), ("0".into(), 0));
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn create_checkout_same_plan_returns_live_pending() {
    let provider = Arc::new(TestProvider::default());
    let (app, router) = stand(&provider);
    let (owner, org) = owned_org(&app, "checkout-same");
    let first = create(&router, &owner, org, "paid_1m").await;
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.body);
    // Spend the rest of the budget: the live checkout still comes back.
    psql(
        "postgres",
        &[("org", org.to_string())],
        "INSERT INTO public.billing_rate (organization_id,kind,created_at) SELECT :'org','mutation',now()-interval '1 minute' FROM generate_series(1,9);",
    );
    let again = create(&router, &owner, org, "paid_1m").await;
    assert_eq!(again.status, StatusCode::CREATED, "{}", again.body);
    assert_eq!(again.body, first.body);
    assert_eq!((spent(org), provider.creates()), ("10".into(), 1));
    // Another plan needs the provider: the spent budget answers first.
    let other = create(&router, &owner, org, "paid_5m").await;
    assert_eq!(
        other.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        other.body
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn create_checkout_stored_active_409() {
    let provider = Arc::new(TestProvider::default());
    let (app, router) = stand(&provider);
    let (owner, org) = owned_org(&app, "checkout-stored");
    for state in ["active", "past_due", "pending"] {
        subscribe(org, state);
        let answer = create(&router, &owner, org, "paid_5m").await;
        assert_eq!(
            answer.status,
            StatusCode::CONFLICT,
            "{state}: {}",
            answer.body
        );
        assert_eq!(answer.body["code"], "invalid_state");
    }
    assert_eq!((spent(org), provider.creates()), ("0".into(), 0));
    // A canceled subscription is bought again through a checkout.
    subscribe(org, "canceled");
    assert_eq!(
        create(&router, &owner, org, "paid_5m").await.status,
        StatusCode::CREATED
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn create_checkout_rate_limited_429() {
    let provider = Arc::new(TestProvider::default());
    let (app, router) = stand(&provider);
    let (owner, org) = owned_org(&app, "checkout-limited");
    // Ten calls, the oldest 39 min ago: it leaves the hour in 21 min.
    psql(
        "postgres",
        &[("org", org.to_string())],
        "INSERT INTO public.billing_rate (organization_id,kind,created_at)
         SELECT :'org','mutation',now()-interval '39 minutes'+make_interval(secs => i) FROM generate_series(0,9) AS i;
         INSERT INTO public.billing_rate (organization_id,kind,created_at)
         SELECT :'org','mutation',now()-interval '2 hours' FROM generate_series(1,5);",
    );
    let answer = create(&router, &owner, org, "paid_1m").await;
    assert_eq!(
        answer.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        answer.body
    );
    assert_eq!(
        (answer.body["code"].as_str(), answer.body["scope"].as_str()),
        (Some("rate_limited"), Some("organization"))
    );
    let wait = retry_after(&answer);
    assert!((1_255..=1_270).contains(&wait), "Retry-After {wait}");
    assert_eq!(provider.creates(), 0);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn checkout_pending_replaced_on_other_plan() {
    let provider = Arc::new(TestProvider::default());
    let (app, router) = stand(&provider);
    let (owner, org) = owned_org(&app, "checkout-replace");
    let old = create(&router, &owner, org, "paid_100k").await;
    assert_eq!(old.status, StatusCode::CREATED, "{}", old.body);
    let old_ref = scalar(
        org,
        "SELECT provider_session_ref FROM public.checkout WHERE organization_id=:'org'",
    );
    // The provider cannot close the old session: nothing changes but the budget.
    provider.revoke_down.store(true, Ordering::SeqCst);
    let failed = create(&router, &owner, org, "paid_1m").await;
    assert_eq!(
        failed.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        failed.body
    );
    assert_eq!(retry_after(&failed), 30);
    assert_eq!(
        (pending(org), spent(org), provider.creates()),
        ("1".into(), "2".into(), 1)
    );
    provider.revoke_down.store(false, Ordering::SeqCst);
    let new = create(&router, &owner, org, "paid_1m").await;
    assert_eq!(new.status, StatusCode::CREATED, "{}", new.body);
    assert_ne!(new.body["id"], old.body["id"]);
    assert_eq!(new.body["plan_id"], "paid_1m");
    assert_eq!(
        *provider.revoked.lock().expect("revoked"),
        vec![old_ref.clone()]
    );
    let rows = scalar(
        org,
        "SELECT string_agg(plan_id || ':' || state || ':' || (url IS NULL) || ':' || (terminal_at IS NOT NULL), ',' ORDER BY created_at) FROM public.checkout WHERE organization_id=:'org'",
    );
    assert_eq!(
        rows,
        "paid_100k:expired:true:true,paid_1m:pending:false:false"
    );
    assert_eq!(spent(org), "3");
}

/// A `pending` past `expires_at` becomes `expired` before the checks: the
/// same plan then gets a new checkout instead of the dead one.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn checkout_pending_expires_after_24h() {
    let provider = Arc::new(TestProvider::default());
    let (app, router) = stand(&provider);
    let (owner, org) = owned_org(&app, "checkout-expiry");
    psql(
        "postgres",
        &[("org", org.to_string())],
        "INSERT INTO public.checkout (organization_id,plan_id,provider,provider_session_ref,url,created_at,expires_at)
         VALUES (:'org','paid_1m','test','cs_stale','https://provider.test/checkout/cs_stale',now()-interval '25 hours',now()-interval '1 hour');",
    );
    let answer = create(&router, &owner, org, "paid_1m").await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    let rows = scalar(
        org,
        "SELECT string_agg(coalesce(provider_session_ref,'-') || ':' || state || ':' || (url IS NULL), ',' ORDER BY created_at) FROM public.checkout WHERE organization_id=:'org'",
    );
    let fresh = format!(
        "cs_{}",
        provider.last_id.lock().expect("id").expect("id").simple()
    );
    assert_eq!(rows, format!("cs_stale:expired:true,{fresh}:pending:false"));
    // An expired session is not revoked: it is already closed.
    assert!(provider.revoked.lock().expect("revoked").is_empty());
    assert_eq!(spent(org), "1");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn billing_rate_limits() {
    let provider = Arc::new(TestProvider::default());
    let (app, router) = stand(&provider);
    let (owner, org) = owned_org(&app, "checkout-budget");
    // A failed provider call counts.
    provider.down.store(true, Ordering::SeqCst);
    let failed = create(&router, &owner, org, "paid_1m").await;
    assert_eq!(
        (failed.status, failed.body["code"].as_str()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some("temporarily_unavailable")
        )
    );
    assert_eq!(retry_after(&failed), 30);
    assert_eq!((spent(org), pending(org)), ("1".into(), "0".into()));
    provider.down.store(false, Ordering::SeqCst);
    // Refusals before the provider do not.
    assert_eq!(
        create(&router, &owner, org, "trial").await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    {
        let _pause = BillingWritePause::set();
        assert_eq!(
            create(&router, &owner, org, "paid_1m").await.status,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    assert_eq!(spent(org), "1");
    // Nine more calls fill the hour; the live checkout still comes back.
    for call in 0..9 {
        let plan = if call % 2 == 0 { "paid_1m" } else { "paid_5m" };
        let answer = create(&router, &owner, org, plan).await;
        assert_eq!(
            answer.status,
            StatusCode::CREATED,
            "{call}: {}",
            answer.body
        );
    }
    assert_eq!(spent(org), "10");
    assert_eq!(
        create(&router, &owner, org, "paid_1m").await.status,
        StatusCode::CREATED
    );
    let eleventh = create(&router, &owner, org, "paid_10m").await;
    assert_eq!(
        eleventh.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        eleventh.body
    );
    assert_eq!(eleventh.body["scope"], "organization");
    assert!((3_500..=3_600).contains(&retry_after(&eleventh)));
    // The counter lives in the database: a restarted API sees it.
    let (_, restarted) = stand(&provider);
    let after_restart = create(&restarted, &owner, org, "paid_10m").await;
    assert_eq!(after_restart.status, StatusCode::TOO_MANY_REQUESTS);
    // A 409 is not spent either.
    subscribe(org, "active");
    assert_eq!(
        create(&restarted, &owner, org, "paid_10m").await.status,
        StatusCode::CONFLICT
    );
    assert_eq!(spent(org), "10");
    assert_eq!(provider.creates(), 10);
}

/// Two requests at once: the second waits for the organization lock and
/// finds the first one's checkout.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn billing_rate_limits_race_one_pending() {
    let provider = Arc::new(TestProvider::default());
    provider.delay_ms.store(300, Ordering::SeqCst);
    let (app, router) = stand(&provider);
    let (owner, org) = owned_org(&app, "checkout-race");
    let (first, second) = tokio::join!(
        create(&router, &owner, org, "paid_1m"),
        create(&router, &owner, org, "paid_1m")
    );
    assert_eq!(
        (first.status, second.status),
        (StatusCode::CREATED, StatusCode::CREATED),
        "{} {}",
        first.body,
        second.body
    );
    assert_eq!(first.body["id"], second.body["id"]);
    assert_eq!(
        (pending(org), spent(org), provider.creates()),
        ("1".into(), "1".into(), 1)
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn idempotency_key_replay_and_conflict() {
    let provider = Arc::new(TestProvider::default());
    let (app, router) = stand(&provider);
    let (owner, org) = owned_org(&app, "checkout-key");
    let key = Uuid::new_v4().to_string();
    let first = post(&router, &owner, org, "paid_1m", Some(&key)).await;
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.body);
    let replay = post(&router, &owner, org, "paid_1m", Some(&key)).await;
    assert_eq!(
        (replay.status, &replay.body),
        (StatusCode::CREATED, &first.body)
    );
    assert_eq!((spent(org), provider.creates()), ("1".into(), 1));
    let other = post(&router, &owner, org, "paid_5m", Some(&key)).await;
    assert_eq!(
        other.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        other.body
    );
    assert_eq!(
        other.body["details"],
        json!({"fields":[{"path":"header.Idempotency-Key","code":"reused"}]})
    );
    // The replay shows the checkout as it is now: paid, without its URL.
    psql(
        "postgres",
        &[("org", org.to_string())],
        "UPDATE public.checkout SET state='completed',url=NULL,terminal_at=now() WHERE organization_id=:'org';",
    );
    let paid = post(&router, &owner, org, "paid_1m", Some(&key)).await;
    assert_eq!(paid.status, StatusCode::CREATED, "{}", paid.body);
    assert_eq!(
        (
            paid.body["id"].clone(),
            paid.body["state"].as_str(),
            paid.body["url"].clone()
        ),
        (first.body["id"].clone(), Some("completed"), Value::Null)
    );
    for (header, code) in [(None, "required"), (Some("not-a-uuid"), "invalid_format")] {
        let answer = post(&router, &owner, org, "paid_1m", header).await;
        assert_eq!(
            answer.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            answer.body
        );
        assert_eq!(
            answer.body["details"]["fields"][0],
            json!({"path":"header.Idempotency-Key","code":code})
        );
    }
    assert_eq!((spent(org), provider.creates()), ("1".into(), 1));
}

/// A release build compiles no provider (D-11): payment mutations are 503.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn create_checkout_without_providers_503() {
    let app = app();
    let (owner, org) = owned_org(&app, "checkout-release");
    let router = http::router(app).0;
    let answer = create(&router, &owner, org, "paid_1m").await;
    assert_eq!(
        answer.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        answer.body
    );
    assert_eq!(answer.body["code"], "temporarily_unavailable");
    assert_eq!(retry_after(&answer), 30);
    assert_eq!((spent(org), pending(org)), ("0".into(), "0".into()));
}
