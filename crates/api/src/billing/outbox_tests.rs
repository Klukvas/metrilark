//! The provider outbox against the task PostgreSQL (4-04 S11): calls go out
//! only after the transaction that wrote them committed, unavailable
//! providers are retried with backoff, `held` rows and their organization's
//! later rows wait, the restore pause stops the sender, and a deletion's
//! cancel resumes only what the deletion itself cancelled (ADR-0007 п. 6,
//! N3-13). Retries are made due by moving `next_attempt_at`; nothing waits.
//! Every pass is scoped to the test's own organizations.
use super::Providers;
use crate::http;
use crate::tenancy::usage_fixture::{Member, app, member, organization, psql, settings};
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, Utc};
use metrilark_billing::adapter::{
    AdapterError, AdapterFuture, ChangeTiming, CheckoutSession, ProviderAdapter,
    ProviderSubscription, WebhookRejected,
};
use metrilark_billing::webhook::{ProviderRef, WebhookEvent};
use metrilark_storage::billing::{OutboxRun, PgProviderOutbox};
use metrilark_storage::lifecycle_copy::{LifecycleCopy, PutFuture};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
use uuid::Uuid;

const PROVIDER: &str = "test";

/// Records every call as `<kind> <reference>`; can be down or refuse.
#[derive(Debug, Default)]
struct TestProvider {
    down: AtomicBool,
    refuses: AtomicBool,
    calls: Mutex<Vec<String>>,
}

impl TestProvider {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }

    fn record<'a>(
        &'a self,
        kind: &'static str,
        reference: &'a ProviderRef,
    ) -> AdapterFuture<'a, ()> {
        Box::pin(async move {
            self.calls
                .lock()
                .expect("calls")
                .push(format!("{kind} {}", reference.as_str()));
            if self.down.load(Ordering::SeqCst) {
                return Err(AdapterError::Unavailable);
            }
            if self.refuses.load(Ordering::SeqCst) {
                return Err(AdapterError::Refused);
            }
            Ok(())
        })
    }
}

fn unused<'a, T: Send + 'a>() -> AdapterFuture<'a, T> {
    Box::pin(async { panic!("the outbox makes only cancel and resume calls") })
}

impl ProviderAdapter for TestProvider {
    fn create_checkout<'a>(&'a self, _: Uuid, _: &'a str) -> AdapterFuture<'a, CheckoutSession> {
        unused()
    }
    fn revoke_checkout<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        unused()
    }
    fn change_plan<'a>(
        &'a self,
        _: &'a ProviderRef,
        _: &'a str,
        _: ChangeTiming,
    ) -> AdapterFuture<'a, ()> {
        unused()
    }
    fn cancel_at_period_end<'a>(&'a self, reference: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        self.record("cancel_at_period_end", reference)
    }
    fn cancel_now<'a>(&'a self, reference: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        self.record("cancel_now", reference)
    }
    fn resume<'a>(&'a self, reference: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        self.record("resume", reference)
    }
    fn fetch_subscription<'a>(
        &'a self,
        _: &'a ProviderRef,
    ) -> AdapterFuture<'a, ProviderSubscription> {
        unused()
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

/// A lifecycle copy that keeps every object: a deletion's cancel commits
/// only after its `cancelled` object is written.
#[derive(Debug, Default)]
struct AcceptingCopy;
impl LifecycleCopy for AcceptingCopy {
    fn put<'a>(&'a self, _: &'a str, _: Vec<u8>) -> PutFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

struct Stand {
    app: http::App,
    router: axum::Router,
    provider: Arc<TestProvider>,
    outbox: PgProviderOutbox,
}

fn stand() -> Stand {
    let provider = Arc::new(TestProvider::default());
    let adapter: Arc<dyn ProviderAdapter> = provider.clone();
    let app = http::App {
        billing: Providers::with(vec![(PROVIDER, adapter)]),
        copy: Arc::new(AcceptingCopy),
        ..app()
    };
    let router = http::router(app.clone()).0;
    let outbox = PgProviderOutbox::new(&settings("cp_api")).expect("outbox");
    Stand {
        app,
        router,
        provider,
        outbox,
    }
}

impl Stand {
    async fn pass(&self, organizations: &[Uuid]) -> OutboxRun {
        self.outbox
            .run_for(&self.app.billing.handles(), organizations)
            .await
            .expect("outbox pass")
    }
}

fn reference(org: Uuid) -> String {
    format!("sub_{}", org.simple())
}

/// An owner and an organization paying for `paid_1m` through the test
/// provider; `cancelling` is the owner's own cancel of renewal.
fn subscribed(stand: &Stand, label: &str, cancelling: bool) -> (Member, Uuid) {
    let owner = member(&stand.app, label);
    let org = organization(&owner, None);
    psql(
        "postgres",
        &[
            ("org", org.to_string()),
            ("ref", reference(org)),
            ("cancelling", cancelling.to_string()),
        ],
        "INSERT INTO public.subscription (organization_id,plan_id,state,current_period_end,cancel_at_period_end,provider,provider_ref)
         VALUES (:'org','paid_1m','active',now()+interval '20 days',:'cancelling'::boolean,'test',:'ref');",
    );
    (owner, org)
}

/// One outbox row of `org` written outside any deletion.
fn queued(org: Uuid, kind: &str, state: &str, provider: &str) {
    psql(
        "postgres",
        &[
            ("org", org.to_string()),
            ("kind", kind.to_owned()),
            ("state", state.to_owned()),
            ("provider", provider.to_owned()),
            ("ref", reference(org)),
        ],
        "INSERT INTO public.provider_outbox (organization_id,kind,provider,provider_ref,state) VALUES (:'org',:'kind',:'provider',:'ref',:'state');",
    );
}

/// `kind:state:attempts:last_error_code` of every row of `org`, oldest first.
fn rows(org: Uuid) -> String {
    psql(
        "postgres",
        &[("org", org.to_string())],
        "SELECT 'rows|' || coalesce(string_agg(kind || ':' || state || ':' || attempts || ':' || coalesce(last_error_code,'-') || ':' || (done_at IS NOT NULL),',' ORDER BY created_at,id),'') FROM public.provider_outbox WHERE organization_id=:'org';",
    )["rows"]
        .clone()
}

/// Seconds from now to the earliest retry of `org`'s pending rows.
fn retry_in(org: Uuid) -> i64 {
    psql(
        "postgres",
        &[("org", org.to_string())],
        "SELECT 'in|' || round(extract(epoch FROM min(next_attempt_at)-now()))::bigint FROM public.provider_outbox WHERE organization_id=:'org' AND state='pending';",
    )["in"]
        .parse()
        .expect("seconds")
}

/// Every waiting retry of `org` is due now.
fn retries_due(org: Uuid) {
    psql(
        "postgres",
        &[("org", org.to_string())],
        "UPDATE public.provider_outbox SET next_attempt_at=now()-interval '1 second' WHERE organization_id=:'org' AND state='pending';",
    );
}

fn fresh_step_up(caller: &Member) {
    psql(
        "postgres",
        &[("user", caller.user_id.to_string())],
        "UPDATE public.auth_session SET reauth_at=now() WHERE user_id=:'user';",
    );
}

async fn deletion(stand: &Stand, owner: &Member, org: Uuid, method: Method) -> StatusCode {
    fresh_step_up(owner);
    let request = Request::builder()
        .method(method)
        .uri(format!(
            "/api/v1/orgs/{}/deletion",
            crate::dto::typeid("org", org)
        ))
        .header("cookie", &owner.cookie)
        .header("origin", "http://127.0.0.1")
        .header("x-csrf-token", &owner.csrf)
        .body(Body::empty())
        .expect("request");
    let response = stand
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("response");
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 16).await.expect("body");
    assert!(
        status.is_success(),
        "{status}: {}",
        String::from_utf8_lossy(&body)
    );
    status
}

fn sent(run: OutboxRun) -> (u64, u64, u64, u64) {
    (run.sent, run.retried, run.refused, run.errors)
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn provider_outbox_sends_after_commit_and_retries() {
    let stand = stand();
    let (owner, org) = subscribed(&stand, "outbox-commit", false);
    // A transaction that rolls back leaves no call behind.
    psql(
        "postgres",
        &[("org", org.to_string()), ("ref", reference(org))],
        "BEGIN;
INSERT INTO public.provider_outbox (organization_id,kind,provider,provider_ref) VALUES (:'org','cancel_at_period_end','test',:'ref');
ROLLBACK;",
    );
    assert_eq!(sent(stand.pass(&[org]).await), (0, 0, 0, 0));
    assert!(stand.provider.calls().is_empty());

    // The deletion request commits its cancel_at_period_end; the provider is down.
    deletion(&stand, &owner, org, Method::POST).await;
    stand.provider.down.store(true, Ordering::SeqCst);
    assert_eq!(sent(stand.pass(&[org]).await), (0, 1, 0, 0));
    let call = format!("cancel_at_period_end {}", reference(org));
    assert_eq!(stand.provider.calls(), std::slice::from_ref(&call));
    assert_eq!(
        rows(org),
        "cancel_at_period_end:pending:1:unavailable:false"
    );
    assert!((29..=30).contains(&retry_in(org)), "first retry after 30 s");
    // Not due yet: no second call.
    assert_eq!(sent(stand.pass(&[org]).await), (0, 0, 0, 0));
    assert_eq!(stand.provider.calls().len(), 1);
    // The second failure waits twice as long.
    retries_due(org);
    assert_eq!(sent(stand.pass(&[org]).await), (0, 1, 0, 0));
    assert_eq!(
        rows(org),
        "cancel_at_period_end:pending:2:unavailable:false"
    );
    assert!(
        (59..=60).contains(&retry_in(org)),
        "second retry after 60 s"
    );
    // Back up: sent once more and done.
    stand.provider.down.store(false, Ordering::SeqCst);
    retries_due(org);
    assert_eq!(sent(stand.pass(&[org]).await), (1, 0, 0, 0));
    assert_eq!(stand.provider.calls(), [call.clone(), call.clone(), call]);
    assert_eq!(rows(org), "cancel_at_period_end:done:3:-:true");
    assert_eq!(sent(stand.pass(&[org]).await), (0, 0, 0, 0));

    // A refusal is final; a provider this build lacks is retried.
    let (_, refused) = subscribed(&stand, "outbox-refused", false);
    queued(refused, "cancel_now", "pending", PROVIDER);
    let (_, unknown) = subscribed(&stand, "outbox-unknown", false);
    queued(unknown, "cancel_now", "pending", "other");
    stand.provider.refuses.store(true, Ordering::SeqCst);
    assert_eq!(sent(stand.pass(&[refused, unknown]).await), (0, 1, 1, 0));
    assert_eq!(rows(refused), "cancel_now:failed:1:refused:true");
    assert_eq!(rows(unknown), "cancel_now:pending:1:not_configured:false");
    retries_due(refused);
    assert_eq!(sent(stand.pass(&[refused]).await), (0, 0, 0, 0));
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn deletion_cancel_resumes_only_what_deletion_set() {
    let stand = stand();
    // Renewing: the deletion cancels renewal, its cancel resumes it.
    let (owner, renewing) = subscribed(&stand, "outbox-renewing", false);
    deletion(&stand, &owner, renewing, Method::POST).await;
    deletion(&stand, &owner, renewing, Method::DELETE).await;
    assert_eq!(
        rows(renewing),
        "cancel_at_period_end:pending:0:-:false,resume:pending:0:-:false"
    );
    let jobs = psql(
        "postgres",
        &[("org", renewing.to_string())],
        "SELECT 'jobs|' || count(DISTINCT deletion_job_id) || ':' || count(*) FILTER (WHERE deletion_job_id IS NULL) FROM public.provider_outbox WHERE organization_id=:'org';",
    );
    assert_eq!(
        jobs["jobs"], "1:0",
        "both rows belong to the one deletion job"
    );
    // The owner had already cancelled renewal: nothing to undo.
    let (owner, cancelled) = subscribed(&stand, "outbox-cancelled", true);
    deletion(&stand, &owner, cancelled, Method::POST).await;
    deletion(&stand, &owner, cancelled, Method::DELETE).await;
    assert_eq!(rows(cancelled), "");

    assert_eq!(sent(stand.pass(&[renewing, cancelled]).await), (2, 0, 0, 0));
    assert_eq!(
        stand.provider.calls(),
        [
            format!("cancel_at_period_end {}", reference(renewing)),
            format!("resume {}", reference(renewing)),
        ]
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn outbox_held_rows_wait_for_reconcile() {
    let stand = stand();
    let (_, held) = subscribed(&stand, "outbox-held", false);
    queued(held, "cancel_at_period_end", "held", PROVIDER);
    queued(held, "resume", "pending", PROVIDER);
    let (_, other) = subscribed(&stand, "outbox-other", false);
    queued(other, "cancel_now", "pending", PROVIDER);
    // The quarantined row and the one after it wait; the other organization does not.
    assert_eq!(sent(stand.pass(&[held, other]).await), (1, 0, 0, 0));
    assert_eq!(
        stand.provider.calls(),
        [format!("cancel_now {}", reference(other))]
    );
    assert_eq!(
        rows(held),
        "cancel_at_period_end:held:0:-:false,resume:pending:0:-:false"
    );
    // Reconciliation releases it: both go, in the order they were written.
    psql(
        "postgres",
        &[("org", held.to_string())],
        "UPDATE public.provider_outbox SET state='pending' WHERE organization_id=:'org' AND state='held';",
    );
    assert_eq!(sent(stand.pass(&[held]).await), (2, 0, 0, 0));
    assert_eq!(
        stand.provider.calls()[1..],
        [
            format!("cancel_at_period_end {}", reference(held)),
            format!("resume {}", reference(held)),
        ]
    );
}

/// A `maintenance_pause` row of `job`; removed again even when the test
/// fails, because the row is global to the shared test database.
struct Pause(&'static str);
impl Pause {
    fn set(job: &'static str) -> Self {
        psql(
            "postgres",
            &[("job", job.to_owned())],
            "INSERT INTO public.maintenance_pause (job,reason) VALUES (:'job','4-04 S11 test') ON CONFLICT DO NOTHING;",
        );
        Self(job)
    }
}
impl Drop for Pause {
    fn drop(&mut self) {
        psql(
            "postgres",
            &[("job", self.0.to_owned())],
            "DELETE FROM public.maintenance_pause WHERE job=:'job' AND reason='4-04 S11 test';",
        );
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn outbox_idle_under_maintenance_pause() {
    let stand = stand();
    let (_, org) = subscribed(&stand, "outbox-pause", false);
    queued(org, "cancel_now", "pending", PROVIDER);
    for job in ["billing_timers", "all"] {
        let _pause = Pause::set(job);
        let run = stand.pass(&[org]).await;
        assert_eq!(
            run,
            OutboxRun {
                paused: true,
                ..OutboxRun::default()
            },
            "{job}"
        );
        assert!(stand.provider.calls().is_empty(), "{job}");
        assert_eq!(rows(org), "cancel_now:pending:0:-:false", "{job}");
    }
    // Another pause does not hold the sender.
    let _other = Pause::set("retention");
    assert_eq!(sent(stand.pass(&[org]).await), (1, 0, 0, 0));
    assert_eq!(rows(org), "cancel_now:done:1:-:true");
}
