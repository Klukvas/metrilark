//! `changePlan` and `previewPlanChange` over HTTP against the task
//! PostgreSQL (4-04 S9): the situations of the contract, step-up
//! `plan-upgrade-or-cancel`, the budgets, `Idempotency-Key`, the build
//! without providers, and the plan versions the change and the provider's
//! confirmation leave. A test provider keeps one subscription the way a real
//! one would and counts the calls.
use super::Providers;
use crate::http;
use crate::tenancy::usage_fixture::{Member, app, get, member, organization, psql};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode},
};
use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use metrilark_billing::adapter::{
    AdapterError, AdapterFuture, ChangeTiming, CheckoutSession, ProviderAdapter,
    ProviderSubscription, WebhookRejected,
};
use metrilark_billing::webhook::{ProviderRef, ProviderState, WebhookEvent};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
use uuid::Uuid;

const PROVIDER: &str = "test";
const HEADER: &str = "Test-Signature";
const PERIOD_DAYS: i64 = 20;

#[derive(Debug, Default)]
struct TestProvider {
    down: AtomicBool,
    /// The provider's side of the one subscription of a test.
    present: Mutex<Option<ProviderSubscription>>,
    calls: Mutex<Vec<String>>,
}

fn down<'a, T: Send + 'a>() -> AdapterFuture<'a, T> {
    Box::pin(async { Err(AdapterError::Unavailable) })
}

impl TestProvider {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }

    /// Records `call` and changes the subscription, unless the provider is down.
    fn accept<'a>(
        &'a self,
        call: String,
        change: impl FnOnce(&mut ProviderSubscription) + Send + 'a,
    ) -> AdapterFuture<'a, ()> {
        Box::pin(async move {
            self.calls.lock().expect("calls").push(call);
            if self.down.load(Ordering::SeqCst) {
                return Err(AdapterError::Unavailable);
            }
            let mut present = self.present.lock().expect("present");
            change(present.as_mut().ok_or(AdapterError::Unavailable)?);
            Ok(())
        })
    }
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
        plan_id: &'a str,
        timing: ChangeTiming,
    ) -> AdapterFuture<'a, ()> {
        let call = match timing {
            ChangeTiming::Now => format!("change {plan_id} now"),
            ChangeTiming::At(at) => format!("change {plan_id} at {}", at.to_rfc3339()),
        };
        self.accept(call, move |present| match timing {
            ChangeTiming::Now => {
                present.plan_id = plan_id.to_owned();
                present.scheduled_plan_id = None;
            }
            ChangeTiming::At(_) => present.scheduled_plan_id = Some(plan_id.to_owned()),
        })
    }
    fn cancel_at_period_end<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        self.accept("cancel".into(), |present| {
            present.cancel_at_period_end = true
        })
    }
    fn cancel_now<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        down()
    }
    fn resume<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        self.accept("resume".into(), |present| {
            present.cancel_at_period_end = false
        })
    }
    fn fetch_subscription<'a>(
        &'a self,
        _: &'a ProviderRef,
    ) -> AdapterFuture<'a, ProviderSubscription> {
        Box::pin(async move {
            self.calls.lock().expect("calls").push("fetch".into());
            if self.down.load(Ordering::SeqCst) {
                return Err(AdapterError::Unavailable);
            }
            self.present
                .lock()
                .expect("present")
                .clone()
                .ok_or(AdapterError::Unavailable)
        })
    }
    fn signature_header(&self) -> &'static str {
        HEADER
    }
    fn verify_webhook(
        &self,
        signature: Option<&str>,
        body: &[u8],
        _: DateTime<Utc>,
    ) -> Result<WebhookEvent, WebhookRejected> {
        if signature != Some("valid") {
            return Err(WebhookRejected::Unauthorized);
        }
        WebhookEvent::parse(body).map_err(|malformed| WebhookRejected::Malformed(malformed.0))
    }
}

struct Stand {
    router: axum::Router,
    provider: Arc<TestProvider>,
    app: http::App,
}

fn stand() -> Stand {
    let provider = Arc::new(TestProvider::default());
    let adapter: Arc<dyn ProviderAdapter> = provider.clone();
    let app = http::App {
        billing: Providers::with(vec![(PROVIDER, adapter)]),
        ..app()
    };
    Stand {
        router: http::router(app.clone()).0,
        provider,
        app,
    }
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Answer {
    fn code(&self) -> (StatusCode, Option<&str>) {
        (self.status, self.body["code"].as_str())
    }

    fn retry_after(&self) -> u64 {
        self.headers["retry-after"]
            .to_str()
            .expect("text")
            .parse()
            .expect("seconds")
    }
}

fn org_path(org: Uuid, rest: &str) -> String {
    format!(
        "/api/v1/orgs/{}/subscription/{rest}",
        crate::dto::typeid("org", org)
    )
}

async fn send(router: &axum::Router, request: Request<Body>) -> Answer {
    let response = router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1 << 16).await.expect("body");
    Answer {
        status,
        headers,
        body: serde_json::from_slice(&bytes).expect("JSON body"),
    }
}

async fn post_change(
    router: &axum::Router,
    caller: &Member,
    org: Uuid,
    plan: &str,
    key: &str,
) -> Answer {
    let request = Request::builder()
        .method(Method::POST)
        .uri(org_path(org, "change"))
        .header("cookie", &caller.cookie)
        .header("origin", "http://127.0.0.1")
        .header("x-csrf-token", &caller.csrf)
        .header("content-type", "application/json")
        .header("idempotency-key", key)
        .body(Body::from(json!({ "plan_id": plan }).to_string()))
        .expect("request");
    send(router, request).await
}

/// A fresh key for one intent.
async fn change(stand: &Stand, caller: &Member, org: Uuid, plan: &str) -> Answer {
    let key = Uuid::new_v4().to_string();
    post_change(&stand.router, caller, org, plan, &key).await
}

async fn preview(stand: &Stand, caller: &Member, org: Uuid, plan: &str) -> Answer {
    let (status, body) = get(
        &stand.router,
        caller,
        &format!("{}?plan_id={plan}", org_path(org, "change-preview")),
    )
    .await;
    Answer {
        status,
        headers: HeaderMap::new(),
        body,
    }
}

async fn preview_with_headers(stand: &Stand, caller: &Member, org: Uuid, plan: &str) -> Answer {
    let request = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "{}?plan_id={plan}",
            org_path(org, "change-preview")
        ))
        .header("cookie", &caller.cookie)
        .body(Body::empty())
        .expect("request");
    send(&stand.router, request).await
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

fn spent(org: Uuid, kind: &str) -> String {
    scalar(
        org,
        &format!(
            "SELECT count(*) FROM public.billing_rate WHERE organization_id=:'org' AND kind='{kind}'"
        ),
    )
}

/// The plan the next quota window starts with, if a version starts there:
/// `<date>=<plan>` of the newest version at the start of the next month.
fn schedule(org: Uuid) -> String {
    scalar(
        org,
        "SELECT coalesce((SELECT to_char(effective_from AT TIME ZONE 'UTC','YYYY-MM-DD') || '=' || plan_id FROM public.plan_version
           WHERE organization_id=:'org' AND effective_from=date_trunc('month',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'+interval '1 month'
           ORDER BY version DESC LIMIT 1),'')",
    )
}

/// The plan whose limits apply now: the newest version already in force.
fn plan_in_force(org: Uuid) -> String {
    scalar(
        org,
        "SELECT coalesce((SELECT plan_id FROM public.plan_version WHERE organization_id=:'org' AND limits_effective_at<=now() ORDER BY version DESC LIMIT 1),'none')",
    )
}

fn subscription_path(org: Uuid) -> String {
    format!(
        "/api/v1/orgs/{}/subscription",
        crate::dto::typeid("org", org)
    )
}

fn stale_step_up(caller: &Member) {
    psql(
        "postgres",
        &[("user", caller.user_id.to_string())],
        "UPDATE public.auth_session SET reauth_at=now()-interval '11 minutes' WHERE user_id=:'user';",
    );
}

fn fresh_step_up(caller: &Member) {
    psql(
        "postgres",
        &[("user", caller.user_id.to_string())],
        "UPDATE public.auth_session SET reauth_at=now() WHERE user_id=:'user';",
    );
}

fn next_month() -> String {
    let now = Utc::now();
    let (year, month) = if now.month() == 12 {
        (now.year() + 1, 1)
    } else {
        (now.year(), now.month() + 1)
    };
    Utc.with_ymd_and_hms(year, month, 1, 0, 0, 0)
        .single()
        .expect("month start")
        .format("%Y-%m-%d")
        .to_string()
}

/// An owner and an organization paying for `paid_1m` through the test
/// provider; the provider holds the same subscription.
fn subscribed(stand: &Stand, label: &str, state: &str) -> (Member, Uuid) {
    let owner = member(&stand.app, label);
    let org = organization(&owner, None);
    let subscription_ref = format!("sub_{}", org.simple());
    let rows = psql(
        "postgres",
        &[
            ("org", org.to_string()),
            ("state", state.to_owned()),
            ("ref", subscription_ref.clone()),
            ("days", PERIOD_DAYS.to_string()),
        ],
        "INSERT INTO public.subscription (organization_id,plan_id,state,past_due_since,canceled_at,current_period_end,provider,provider_ref)
         VALUES (:'org','paid_1m',:'state',
                 CASE WHEN :'state'='past_due' THEN now() END,
                 CASE WHEN :'state'='canceled' THEN now() END,
                 date_trunc('second',now())+make_interval(days => :'days'::int),'test',:'ref')
         RETURNING 'end|' || extract(epoch FROM current_period_end)::bigint;",
    );
    let end = rows["end"].parse().expect("epoch");
    *stand.provider.present.lock().expect("present") = Some(ProviderSubscription {
        subscription_ref: ProviderRef::try_from(subscription_ref).expect("ref"),
        state: match state {
            "past_due" => ProviderState::PastDue,
            "canceled" => ProviderState::Canceled,
            _ => ProviderState::Active,
        },
        plan_id: "paid_1m".into(),
        current_period_end: Utc.timestamp_opt(end, 0).single(),
        cancel_at_period_end: false,
        canceled_at: None,
        scheduled_plan_id: None,
    });
    (owner, org)
}

fn set_subscription(org: Uuid, assignments: &str) {
    psql(
        "postgres",
        &[("org", org.to_string())],
        &format!("UPDATE public.subscription SET {assignments} WHERE organization_id=:'org';"),
    );
}

/// The provider's `subscription.updated` with its present state.
async fn confirm(stand: &Stand) -> StatusCode {
    let present = stand
        .provider
        .present
        .lock()
        .expect("present")
        .clone()
        .expect("subscription");
    let body = json!({
        "id": format!("evt_{}", Uuid::new_v4().simple()),
        "type": "subscription.updated",
        "created": Utc::now().timestamp() + 1,
        "data": {
            "subscription_ref": present.subscription_ref.as_str(),
            "state": "active", "plan_id": present.plan_id,
            "current_period_end": present.current_period_end,
            "cancel_at_period_end": present.cancel_at_period_end,
        },
    });
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/billing/webhooks/{PROVIDER}"))
        .header("content-type", "application/json")
        .header(HEADER, "valid")
        .body(Body::from(body.to_string()))
        .expect("request");
    let response = stand
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("response");
    response.status()
}

/// The restore pause of billing; removed again even when the test fails,
/// because the row is global to the shared test database.
struct BillingWritePause;
impl BillingWritePause {
    fn set() -> Self {
        psql(
            "postgres",
            &[],
            "INSERT INTO public.maintenance_pause (job,reason) VALUES ('billing_write','4-04 S9 test') ON CONFLICT DO NOTHING;",
        );
        Self
    }
}
impl Drop for BillingWritePause {
    fn drop(&mut self) {
        psql(
            "postgres",
            &[],
            "DELETE FROM public.maintenance_pause WHERE job='billing_write' AND reason='4-04 S9 test';",
        );
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn change_plan_upgrade_202_after_step_up() {
    let stand = stand();
    let (owner, org) = subscribed(&stand, "change-upgrade", "active");
    let versions = scalar(
        org,
        "SELECT count(*) FROM public.plan_version WHERE organization_id=:'org'",
    );
    stale_step_up(&owner);
    let stale = change(&stand, &owner, org, "paid_5m").await;
    assert_eq!(
        stale.code(),
        (StatusCode::FORBIDDEN, Some("reauth_required"))
    );
    assert!(stale.body.get("details").is_none_or(Value::is_null));
    assert_eq!(
        (stand.provider.calls().len(), spent(org, "mutation")),
        (0, "0".into())
    );
    fresh_step_up(&owner);
    let answer = change(&stand, &owner, org, "paid_5m").await;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    // The plan moves when the provider confirms it (D-14).
    assert_eq!(
        (
            answer.body["state"].as_str(),
            answer.body["plan_id"].as_str()
        ),
        (Some("active"), Some("paid_1m"))
    );
    assert_eq!(stand.provider.calls(), ["change paid_5m now"]);
    assert_eq!(spent(org, "mutation"), "1");
    assert_eq!(
        scalar(
            org,
            "SELECT count(*) FROM public.plan_version WHERE organization_id=:'org'"
        ),
        versions
    );
    assert_eq!(confirm(&stand).await, StatusCode::OK);
    assert_eq!(plan_in_force(org), "paid_5m");
    let (_, body) = get(&stand.router, &owner, &subscription_path(org)).await;
    assert_eq!(body["plan_id"], "paid_5m");
    // Admin and a foreign owner never reach the provider.
    let admin = member(&stand.app, "change-admin");
    psql(
        "postgres",
        &[
            ("org", org.to_string()),
            ("user", admin.user_id.to_string()),
        ],
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES (:'org',:'user','admin');",
    );
    let refused = change(&stand, &admin, org, "paid_10m").await;
    assert_eq!(
        refused.code(),
        (StatusCode::FORBIDDEN, Some("insufficient_role"))
    );
    let stranger = member(&stand.app, "change-stranger");
    let foreign = change(&stand, &stranger, org, "paid_10m").await;
    assert_eq!(foreign.status, StatusCode::FORBIDDEN);
    assert_eq!(stand.provider.calls().len(), 1);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn change_plan_downgrade_scheduled_for_next_window() {
    let stand = stand();
    let (owner, org) = subscribed(&stand, "change-downgrade", "active");
    let in_force = plan_in_force(org);
    // A downgrade is protective: no step-up.
    stale_step_up(&owner);
    let answer = change(&stand, &owner, org, "paid_100k").await;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    assert_eq!(
        (
            answer.body["plan_id"].as_str(),
            answer.body["scheduled_plan_id"].as_str()
        ),
        (Some("paid_1m"), Some("paid_100k"))
    );
    let start = next_month();
    assert_eq!(
        stand.provider.calls(),
        [format!("change paid_100k at {start}T00:00:00+00:00")]
    );
    assert_eq!(schedule(org), format!("{start}=paid_100k"));
    assert_eq!(plan_in_force(org), in_force);
    // The provider's echo names the current plan: nothing moves.
    assert_eq!(confirm(&stand).await, StatusCode::OK);
    assert_eq!(schedule(org), format!("{start}=paid_100k"));
    assert_eq!(
        scalar(
            org,
            "SELECT scheduled_plan_id FROM public.subscription WHERE organization_id=:'org'"
        ),
        "paid_100k"
    );
    // The same downgrade again: 202 without the provider or the budget.
    let repeat = change(&stand, &owner, org, "paid_100k").await;
    assert_eq!(repeat.status, StatusCode::ACCEPTED);
    assert_eq!(repeat.body["scheduled_plan_id"], "paid_100k");
    assert_eq!(
        (stand.provider.calls().len(), spent(org, "mutation")),
        (1, "1".into())
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn change_plan_cancel_scheduled_downgrade_202() {
    let stand = stand();
    let (owner, org) = subscribed(&stand, "change-keep", "active");
    assert_eq!(
        change(&stand, &owner, org, "paid_100k").await.status,
        StatusCode::ACCEPTED
    );
    // Keeping the current plan is not an upgrade: no step-up, no charge.
    stale_step_up(&owner);
    let kept = change(&stand, &owner, org, "paid_1m").await;
    assert_eq!(kept.status, StatusCode::ACCEPTED, "{}", kept.body);
    assert_eq!(
        (
            kept.body["plan_id"].as_str(),
            kept.body["scheduled_plan_id"].clone()
        ),
        (Some("paid_1m"), Value::Null)
    );
    assert_eq!(stand.provider.calls()[1], "change paid_1m now");
    assert_eq!(schedule(org), format!("{}=paid_1m", next_month()));
    assert_eq!(confirm(&stand).await, StatusCode::OK);
    assert_eq!(schedule(org), format!("{}=paid_1m", next_month()));
    // Now the current plan has no schedule: the same request is a 409.
    let again = change(&stand, &owner, org, "paid_1m").await;
    assert_eq!(again.code(), (StatusCode::CONFLICT, Some("invalid_state")));
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn change_plan_upgrade_drops_a_scheduled_downgrade() {
    let stand = stand();
    let (owner, org) = subscribed(&stand, "change-over", "active");
    assert_eq!(
        change(&stand, &owner, org, "paid_100k").await.status,
        StatusCode::ACCEPTED
    );
    let answer = change(&stand, &owner, org, "paid_5m").await;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    assert_eq!(confirm(&stand).await, StatusCode::OK);
    assert_eq!(plan_in_force(org), "paid_5m");
    assert_eq!(schedule(org), format!("{}=paid_5m", next_month()));
    assert_eq!(
        scalar(
            org,
            "SELECT coalesce(scheduled_plan_id,'none') FROM public.subscription WHERE organization_id=:'org'"
        ),
        "none"
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn change_plan_cancel_and_resume_202() {
    let stand = stand();
    let (owner, org) = subscribed(&stand, "change-cancel", "active");
    stale_step_up(&owner);
    let stale = change(&stand, &owner, org, "cancel").await;
    assert_eq!(
        stale.code(),
        (StatusCode::FORBIDDEN, Some("reauth_required"))
    );
    // `resume` without a scheduled cancel is a 409.
    let early = change(&stand, &owner, org, "resume").await;
    assert_eq!(early.code(), (StatusCode::CONFLICT, Some("invalid_state")));
    fresh_step_up(&owner);
    let cancel = change(&stand, &owner, org, "cancel").await;
    assert_eq!(cancel.status, StatusCode::ACCEPTED, "{}", cancel.body);
    assert_eq!(cancel.body["cancel_at_period_end"], false);
    assert_eq!(stand.provider.calls(), ["cancel"]);
    assert_eq!(confirm(&stand).await, StatusCode::OK);
    let (_, body) = get(&stand.router, &owner, &subscription_path(org)).await;
    assert_eq!(body["cancel_at_period_end"], true);
    // Again: 202 without the provider. A plan change waits for `resume`.
    assert_eq!(
        change(&stand, &owner, org, "cancel").await.status,
        StatusCode::ACCEPTED
    );
    let switch = change(&stand, &owner, org, "paid_5m").await;
    assert_eq!(switch.code(), (StatusCode::CONFLICT, Some("invalid_state")));
    // Resume is protective: no step-up.
    stale_step_up(&owner);
    let resumed = change(&stand, &owner, org, "resume").await;
    assert_eq!(resumed.status, StatusCode::ACCEPTED, "{}", resumed.body);
    assert_eq!(stand.provider.calls(), ["cancel", "resume"]);
    assert_eq!(spent(org, "mutation"), "2");
    // After the period end there is nothing to resume.
    set_subscription(
        org,
        "cancel_at_period_end=true,current_period_end=now()-interval '1 minute'",
    );
    let late = change(&stand, &owner, org, "resume").await;
    assert_eq!(late.code(), (StatusCode::CONFLICT, Some("invalid_state")));
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn change_plan_invalid_state_409() {
    let stand = stand();
    // No subscription (trial) and a canceled one.
    let owner = member(&stand.app, "change-none");
    let org = organization(&owner, None);
    for plan in ["paid_5m", "cancel", "resume"] {
        let answer = change(&stand, &owner, org, plan).await;
        assert_eq!(
            answer.code(),
            (StatusCode::CONFLICT, Some("invalid_state")),
            "{plan}"
        );
    }
    let (owner, org) = subscribed(&stand, "change-canceled", "canceled");
    let answer = change(&stand, &owner, org, "paid_5m").await;
    assert_eq!(answer.code(), (StatusCode::CONFLICT, Some("invalid_state")));
    // The same plan without a schedule.
    let (owner, org) = subscribed(&stand, "change-same", "active");
    let same = change(&stand, &owner, org, "paid_1m").await;
    assert_eq!(same.code(), (StatusCode::CONFLICT, Some("invalid_state")));
    // past_due: no plan change, cancel allowed.
    let (owner, org) = subscribed(&stand, "change-due", "past_due");
    let switch = change(&stand, &owner, org, "paid_100k").await;
    assert_eq!(switch.code(), (StatusCode::CONFLICT, Some("invalid_state")));
    assert_eq!(
        change(&stand, &owner, org, "cancel").await.status,
        StatusCode::ACCEPTED
    );
    assert_eq!(stand.provider.calls(), ["cancel"]);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn change_plan_not_self_serve_422() {
    let stand = stand();
    let (owner, org) = subscribed(&stand, "change-catalog", "active");
    psql(
        "postgres",
        &[],
        "INSERT INTO public.plan (id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve)
         VALUES ('billing-s9-on-request','On request',30000000,120,150,20000,3000000,false) ON CONFLICT (id) DO NOTHING;",
    );
    for plan in ["trial", "internal", "no_such_plan", "billing-s9-on-request"] {
        let answer = change(&stand, &owner, org, plan).await;
        assert_eq!(
            answer.code(),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("validation_failed")),
            "{plan}"
        );
        assert_eq!(
            answer.body["details"]["fields"],
            json!([{"path": "/plan_id", "code": "not_allowed"}])
        );
        let previewed = preview(&stand, &owner, org, plan).await;
        assert_eq!(
            previewed.body["details"]["fields"],
            json!([{"path": "query.plan_id", "code": "not_allowed"}]),
            "{plan}"
        );
    }
    psql(
        "postgres",
        &[],
        "DELETE FROM public.plan WHERE id='billing-s9-on-request';",
    );
    assert!(stand.provider.calls().is_empty());
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn change_plan_billing_restoring_503() {
    let stand = stand();
    let (owner, org) = subscribed(&stand, "change-restore", "active");
    {
        let _pause = BillingWritePause::set();
        let answer = post_change(
            &stand.router,
            &owner,
            org,
            "paid_100k",
            &Uuid::new_v4().to_string(),
        )
        .await;
        assert_eq!(
            answer.code(),
            (StatusCode::SERVICE_UNAVAILABLE, Some("billing_restoring"))
        );
        assert_eq!(answer.retry_after(), 120);
        // The preview is not a payment mutation.
        assert_eq!(
            preview(&stand, &owner, org, "paid_100k").await.status,
            StatusCode::OK
        );
    }
    assert_eq!(stand.provider.calls(), ["fetch"]);
    assert_eq!(spent(org, "mutation"), "0");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn change_plan_idempotency_replay_and_conflict() {
    let stand = stand();
    let (owner, org) = subscribed(&stand, "change-key", "active");
    let key = Uuid::new_v4().to_string();
    let first = post_change(&stand.router, &owner, org, "paid_100k", &key).await;
    assert_eq!(first.status, StatusCode::ACCEPTED);
    let replay = post_change(&stand.router, &owner, org, "paid_100k", &key).await;
    assert_eq!(
        (replay.status, &replay.body),
        (StatusCode::ACCEPTED, &first.body)
    );
    let reused = post_change(&stand.router, &owner, org, "paid_5m", &key).await;
    assert_eq!(
        reused.body["details"]["fields"],
        json!([{"path": "header.Idempotency-Key", "code": "reused"}])
    );
    assert_eq!(
        (stand.provider.calls().len(), spent(org, "mutation")),
        (1, "1".into())
    );
    let missing = Request::builder()
        .method(Method::POST)
        .uri(org_path(org, "change"))
        .header("cookie", &owner.cookie)
        .header("origin", "http://127.0.0.1")
        .header("x-csrf-token", &owner.csrf)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"plan_id":"paid_5m"}"#))
        .expect("request");
    let missing = send(&stand.router, missing).await;
    assert_eq!(
        missing.body["details"]["fields"],
        json!([{"path": "header.Idempotency-Key", "code": "required"}])
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn change_plan_provider_down_503_spends_the_budget() {
    let stand = stand();
    let (owner, org) = subscribed(&stand, "change-down", "active");
    stand.provider.down.store(true, Ordering::SeqCst);
    let answer = change(&stand, &owner, org, "paid_100k").await;
    assert_eq!(
        answer.code(),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some("temporarily_unavailable")
        )
    );
    assert_eq!(answer.retry_after(), 30);
    assert_eq!(spent(org, "mutation"), "1");
    // Nothing was scheduled.
    assert_eq!(schedule(org), "");
    let previewed = preview_with_headers(&stand, &owner, org, "paid_100k").await;
    assert_eq!(
        previewed.code(),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some("temporarily_unavailable")
        )
    );
    assert_eq!(previewed.retry_after(), 30);
    assert_eq!(spent(org, "preview"), "1");
}

/// A subscription of a provider this API is not configured with: its
/// reference means nothing to the configured one, so neither the change nor
/// the preview asks it, and no budget is spent (as without providers, D-11).
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn change_plan_other_provider_503_without_a_call() {
    let stand = stand();
    let (owner, org) = subscribed(&stand, "change-other-provider", "active");
    set_subscription(org, "provider='other'");
    for plan in ["paid_5m", "cancel"] {
        fresh_step_up(&owner);
        let answer = change(&stand, &owner, org, plan).await;
        assert_eq!(
            answer.code(),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Some("temporarily_unavailable")
            ),
            "{plan}"
        );
        assert_eq!(answer.retry_after(), 30, "{plan}");
        let previewed = preview_with_headers(&stand, &owner, org, plan).await;
        assert_eq!(
            previewed.code(),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Some("temporarily_unavailable")
            ),
            "{plan}"
        );
    }
    assert!(
        stand.provider.calls().is_empty(),
        "{:?}",
        stand.provider.calls()
    );
    assert_eq!(
        (spent(org, "mutation"), spent(org, "preview")),
        ("0".into(), "0".into())
    );
    assert_eq!(schedule(org), "");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn change_plan_without_providers_503() {
    let app = app();
    let router = http::router(app.clone()).0;
    let owner = member(&app, "change-no-provider");
    let org = organization(&owner, None);
    psql(
        "postgres",
        &[("org", org.to_string())],
        "INSERT INTO public.subscription (organization_id,plan_id,state,current_period_end,provider,provider_ref)
         VALUES (:'org','paid_1m','active',now()+interval '20 days','test','sub_' || replace(:'org','-',''));",
    );
    let key = Uuid::new_v4().to_string();
    let answer = post_change(&router, &owner, org, "paid_100k", &key).await;
    assert_eq!(
        answer.code(),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some("temporarily_unavailable")
        )
    );
    let (status, body) = get(
        &router,
        &owner,
        &format!("{}?plan_id=cancel", org_path(org, "change-preview")),
    )
    .await;
    assert_eq!(
        (status, body["code"].as_str()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some("temporarily_unavailable")
        )
    );
    // No provider, no spend (D-11).
    assert_eq!(
        (spent(org, "mutation"), spent(org, "preview")),
        ("0".into(), "0".into())
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn preview_plan_change_kinds_200() {
    let stand = stand();
    let (owner, org) = subscribed(&stand, "preview-kinds", "active");
    let period_end = stand
        .provider
        .present
        .lock()
        .expect("present")
        .as_ref()
        .and_then(|present| present.current_period_end)
        .expect("period end");
    let paid = json!({"kind": "paid", "aggregates": {"value": 25, "unit": "month"}, "raw": {"value": 13, "unit": "month"}});
    let unpaid = json!({"kind": "unpaid", "aggregates": {"value": 92, "unit": "day"}, "raw": {"value": 92, "unit": "day"}});
    let upgrade = preview(&stand, &owner, org, "paid_5m").await;
    assert_eq!(upgrade.status, StatusCode::OK, "{}", upgrade.body);
    assert_eq!(
        (
            upgrade.body["kind"].as_str(),
            upgrade.body["plan_id"].as_str()
        ),
        (Some("upgrade"), Some("paid_5m"))
    );
    assert_eq!(
        upgrade.body["consequences"],
        json!(["stop_point_raised_now"])
    );
    assert_eq!(
        upgrade.body["retention"],
        json!({"current": paid, "after": paid, "changes_at": null})
    );
    assert_eq!(upgrade.body["price"], Value::Null);
    let downgrade = preview(&stand, &owner, org, "paid_100k").await;
    assert_eq!(downgrade.body["kind"], "downgrade");
    assert_eq!(
        downgrade.body["effective_at"],
        format!("{}T00:00:00Z", next_month())
    );
    assert_eq!(
        downgrade.body["consequences"],
        json!(["stop_point_lowered_next_window"])
    );
    // A cancel ends with the provider's period; history shrinks 30 days later.
    let cancel = preview(&stand, &owner, org, "cancel").await;
    assert_eq!(cancel.body["kind"], "cancel");
    assert_eq!(
        cancel.body["effective_at"]
            .as_str()
            .map(|at| at.parse::<DateTime<Utc>>().expect("instant")),
        Some(period_end)
    );
    assert_eq!(cancel.body["retention"]["after"], unpaid);
    assert_eq!(
        cancel.body["retention"]["changes_at"]
            .as_str()
            .map(|at| at.parse::<DateTime<Utc>>().expect("instant")),
        Some(period_end + Duration::days(30))
    );
    assert_eq!(
        cancel.body["consequences"],
        json!([
            "access_ends_at_period_end",
            "retention_reduced",
            "data_deleted_after_grace"
        ])
    );
    // A preview changes nothing; it asks the provider every time.
    assert_eq!(stand.provider.calls(), ["fetch", "fetch", "fetch"]);
    assert_eq!(spent(org, "preview"), "3");
    // Keeping the current plan over a scheduled downgrade is `resume`.
    assert_eq!(
        change(&stand, &owner, org, "paid_100k").await.status,
        StatusCode::ACCEPTED
    );
    let keep = preview(&stand, &owner, org, "paid_1m").await;
    assert_eq!(
        (
            keep.body["kind"].as_str(),
            keep.body["consequences"].clone()
        ),
        (Some("resume"), json!([]))
    );
    // Situations refused by changePlan are refused here too.
    let resume = preview(&stand, &owner, org, "resume").await;
    assert_eq!(resume.code(), (StatusCode::CONFLICT, Some("invalid_state")));
    let (status, body) = get(&stand.router, &owner, &org_path(org, "change-preview")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body["details"]["fields"],
        json!([{"path": "query.plan_id", "code": "required"}])
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn billing_rate_limits_preview_and_mutation() {
    let stand = stand();
    let (owner, org) = subscribed(&stand, "change-budget", "active");
    for call in 0..30 {
        let answer = preview(&stand, &owner, org, "paid_5m").await;
        assert_eq!(answer.status, StatusCode::OK, "{call}: {}", answer.body);
    }
    let limited = preview_with_headers(&stand, &owner, org, "paid_5m").await;
    assert_eq!(
        limited.code(),
        (StatusCode::TOO_MANY_REQUESTS, Some("rate_limited"))
    );
    assert_eq!(limited.body["scope"], "organization");
    assert!((3_500..=3_600).contains(&limited.retry_after()));
    // Mutations have their own budget, shared with createCheckout.
    psql(
        "postgres",
        &[("org", org.to_string())],
        "INSERT INTO public.billing_rate (organization_id,kind) SELECT :'org','mutation' FROM generate_series(1,10);",
    );
    let mutation = change(&stand, &owner, org, "paid_100k").await;
    assert_eq!(
        mutation.code(),
        (StatusCode::TOO_MANY_REQUESTS, Some("rate_limited"))
    );
    assert_eq!(mutation.body["scope"], "organization");
    assert_eq!(stand.provider.calls().len(), 30);
}
