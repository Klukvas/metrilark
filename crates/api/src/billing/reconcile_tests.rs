//! `api billing-reconcile` against the task PostgreSQL (4-04 S12, ADR-0008
//! п. 13 step 10): every read comes before any write, so one unanswered
//! read writes nothing (exit 75, D-16); a pass sets the provider's state, a
//! repeated one changes nothing, `internal` organizations and the
//! `billing_write` pause row are left alone, and the daily pass (D-17)
//! stops under the `billing_timers` pause. Every pass is scoped to the
//! test's own organizations.
use super::reconcile::line;
use crate::tenancy::usage_fixture::{app, member, organization, psql, settings};
use chrono::{DateTime, Duration, TimeDelta, Utc};
use metrilark_billing::adapter::{
    AdapterError, AdapterFuture, ChangeTiming, CheckoutSession, ProviderAdapter, ProviderCheckout,
    ProviderSubscription, WebhookRejected,
};
use metrilark_billing::reconcile::Ending;
use metrilark_billing::webhook::{ProviderRef, ProviderState, WebhookEvent};
use metrilark_storage::billing::{PgReconcile, ProviderHandle, ReconcileCounts};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use uuid::Uuid;

mod checkouts;

const PROVIDER: &str = "test";

/// Answers `fetch_subscription` and `fetch_checkout` from `subscriptions`
/// and `checkouts`; a reference in `down` goes unanswered, one it does not
/// know is refused.
#[derive(Debug, Default)]
struct TestProvider {
    subscriptions: Mutex<HashMap<String, ProviderSubscription>>,
    checkouts: Mutex<HashMap<String, ProviderCheckout>>,
    down: Mutex<HashSet<String>>,
}

impl TestProvider {
    fn reports(&self, org: Uuid, state: ProviderState) {
        let end = period_end(org);
        self.subscriptions.lock().expect("subscriptions").insert(
            reference(org),
            ProviderSubscription {
                subscription_ref: ProviderRef::try_from(reference(org)).expect("ref"),
                state,
                plan_id: "paid_1m".into(),
                current_period_end: Some(end),
                cancel_at_period_end: false,
                canceled_at: None,
                scheduled_plan_id: None,
            },
        );
    }

    fn unanswered(&self, org: Uuid, down: bool) {
        let mut set = self.down.lock().expect("down");
        if down {
            set.insert(reference(org));
        } else {
            set.remove(&reference(org));
        }
    }
}

fn unavailable<'a, T: Send + 'a>() -> AdapterFuture<'a, T> {
    Box::pin(async { Err(AdapterError::Unavailable) })
}

impl ProviderAdapter for TestProvider {
    fn create_checkout<'a>(&'a self, _: Uuid, _: &'a str) -> AdapterFuture<'a, CheckoutSession> {
        unavailable()
    }
    fn revoke_checkout<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        unavailable()
    }
    fn change_plan<'a>(
        &'a self,
        _: &'a ProviderRef,
        _: &'a str,
        _: ChangeTiming,
    ) -> AdapterFuture<'a, ()> {
        unavailable()
    }
    fn cancel_at_period_end<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        unavailable()
    }
    fn cancel_now<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        unavailable()
    }
    fn resume<'a>(&'a self, _: &'a ProviderRef) -> AdapterFuture<'a, ()> {
        unavailable()
    }
    fn fetch_subscription<'a>(
        &'a self,
        reference: &'a ProviderRef,
    ) -> AdapterFuture<'a, ProviderSubscription> {
        let down = self.down.lock().expect("down").contains(reference.as_str());
        let known = self
            .subscriptions
            .lock()
            .expect("subscriptions")
            .get(reference.as_str())
            .cloned();
        Box::pin(async move {
            if down {
                return Err(AdapterError::Unavailable);
            }
            known.ok_or(AdapterError::Refused)
        })
    }
    fn fetch_checkout<'a>(
        &'a self,
        reference: &'a ProviderRef,
    ) -> AdapterFuture<'a, ProviderCheckout> {
        let down = self.down.lock().expect("down").contains(reference.as_str());
        let known = self
            .checkouts
            .lock()
            .expect("checkouts")
            .get(reference.as_str())
            .cloned();
        Box::pin(async move {
            if down {
                return Err(AdapterError::Unavailable);
            }
            known.ok_or(AdapterError::Refused)
        })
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

fn reference(org: Uuid) -> String {
    format!("sub_{}", org.simple())
}

/// The stored period end, so a provider row can match it to the second.
fn period_end(org: Uuid) -> DateTime<Utc> {
    let epoch: i64 = field(org, "extract(epoch FROM current_period_end)::bigint::text")
        .parse()
        .expect("epoch");
    DateTime::from_timestamp(epoch, 0).expect("period end")
}

/// An organization paying for `paid_1m` through the test provider, `active`
/// with its period ending in 20 days.
fn subscribed(label: &str) -> Uuid {
    let owner = member(&app(), label);
    let org = organization(&owner, None);
    psql(
        "postgres",
        &[("org", org.to_string()), ("ref", reference(org))],
        "INSERT INTO public.subscription (organization_id,plan_id,state,current_period_end,provider,provider_ref)
         VALUES (:'org','paid_1m','active',date_trunc('second',now())+interval '20 days','test',:'ref');",
    );
    org
}

fn field(org: Uuid, select: &str) -> String {
    psql(
        "postgres",
        &[("org", org.to_string())],
        &format!(
            "SELECT 'out|' || ({select}) FROM public.subscription WHERE organization_id=:'org';"
        ),
    )
    .get("out")
    .cloned()
    .unwrap_or_default()
}

fn state(org: Uuid) -> String {
    field(
        org,
        "state || ',' || (past_due_since IS NOT NULL) || ',' || updated_at::text",
    )
}

/// A `maintenance_pause` row of `job`; removed again even when the test
/// fails, because the row is global to the shared test database.
struct Pause(&'static str);
impl Pause {
    fn set(job: &'static str) -> Self {
        psql(
            "postgres",
            &[("job", job.to_owned())],
            "INSERT INTO public.maintenance_pause (job,reason) VALUES (:'job','4-04 S12 test') ON CONFLICT DO NOTHING;",
        );
        Self(job)
    }

    fn present(&self) -> bool {
        psql(
            "postgres",
            &[("job", self.0.to_owned())],
            "SELECT 'rows|' || count(*) FROM public.maintenance_pause WHERE job=:'job' AND reason='4-04 S12 test';",
        )["rows"]
            == "1"
    }
}
impl Drop for Pause {
    fn drop(&mut self) {
        psql(
            "postgres",
            &[("job", self.0.to_owned())],
            "DELETE FROM public.maintenance_pause WHERE job=:'job' AND reason='4-04 S12 test';",
        );
    }
}

fn since() -> DateTime<Utc> {
    Utc::now() - TimeDelta::hours(1)
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn billing_reconcile_command_exit_codes() {
    let provider = TestProvider::default();
    let handles = [ProviderHandle {
        name: PROVIDER,
        adapter: &provider,
    }];
    let reconcile = PgReconcile::new(&settings("cp_api")).expect("reconcile");
    let billing_write = Pause::set("billing_write");
    // `first` lapsed at the provider; `second` is fine but goes unanswered.
    let (first, second) = (
        subscribed("reconcile-first"),
        subscribed("reconcile-second"),
    );
    provider.reports(first, ProviderState::PastDue);
    provider.reports(second, ProviderState::Active);
    provider.unanswered(second, true);
    // `internal` would be canceled by the provider, `gone` is unknown to it.
    let internal = subscribed("reconcile-internal");
    psql(
        "postgres",
        &[("org", internal.to_string())],
        "INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id)
         SELECT :'org',coalesce(max(version),0)+1,date_trunc('hour',now()),date_trunc('hour',now()),'internal' FROM public.plan_version WHERE organization_id=:'org';",
    );
    provider.reports(internal, ProviderState::Canceled);
    let gone = subscribed("reconcile-gone");
    let scope = [first, second, internal, gone];
    let before = (state(first), state(internal), state(gone));

    let report = reconcile.reconcile_for(&handles, since(), &scope).await;
    assert_eq!(report.ending, Ending::ProviderUnavailable);
    assert_eq!(report.ending.exit_code(), 75);
    assert_eq!((state(first), state(internal), state(gone)), before);

    provider.unanswered(second, false);
    let report = reconcile.reconcile_for(&handles, since(), &scope).await;
    assert_eq!(report.ending, Ending::Reconciled, "{report:?}");
    assert_eq!(report.ending.exit_code(), 0);
    assert_eq!(
        report.counts,
        ReconcileCounts {
            checked: 3,
            changed: 1,
            unchanged: 1,
            missing: 1,
            skipped: 1,
            raced: 0,
            checkouts: 0,
        }
    );
    assert!(
        state(first).starts_with("past_due,true,"),
        "{}",
        state(first)
    );
    assert_eq!(state(internal), before.1, "internal is never reconciled");
    assert_eq!(state(gone), before.2, "a refused read leaves the row");
    let reconciled = (state(first), state(second));

    let again = reconcile.reconcile_for(&handles, since(), &scope).await;
    assert_eq!(again.ending, Ending::Reconciled);
    assert_eq!((again.counts.changed, again.counts.unchanged), (0, 2));
    assert_eq!((state(first), state(second)), reconciled);
    assert!(billing_write.present(), "the command leaves billing_write");

    let printed: serde_json::Value = serde_json::from_str(&line(&again)).expect("json line");
    assert_eq!(printed["result"], "reconciled");
    assert_eq!(printed["unchanged"], 2);
    assert!(!line(&again).contains('\n'));
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn billing_reconcile_daily_stops_under_pause() {
    let provider = TestProvider::default();
    let handles = [ProviderHandle {
        name: PROVIDER,
        adapter: &provider,
    }];
    let reconcile = PgReconcile::new(&settings("cp_api")).expect("reconcile");
    let org = subscribed("reconcile-daily");
    provider.reports(org, ProviderState::PastDue);
    let before = state(org);
    for job in ["billing_timers", "all"] {
        let _pause = Pause::set(job);
        let report = reconcile.daily_for(&handles, &[org]).await.expect("daily");
        assert_eq!(report, None, "{job} stops the daily pass");
        assert_eq!(state(org), before);
    }
    let report = reconcile
        .daily_for(&handles, &[org])
        .await
        .expect("daily")
        .expect("ran");
    assert_eq!(
        (report.ending, report.counts.changed),
        (Ending::Reconciled, 1)
    );
    assert!(state(org).starts_with("past_due,true,"));
}

/// A subscription that ended long before the daily window is not read again.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn billing_reconcile_skips_long_canceled() {
    let provider = TestProvider::default();
    let handles = [ProviderHandle {
        name: PROVIDER,
        adapter: &provider,
    }];
    let reconcile = PgReconcile::new(&settings("cp_api")).expect("reconcile");
    let org = subscribed("reconcile-canceled");
    psql(
        "postgres",
        &[("org", org.to_string())],
        "UPDATE public.subscription SET state='canceled',canceled_at=now()-interval '3 days' WHERE organization_id=:'org';",
    );
    provider.unanswered(org, true);
    let report = reconcile
        .reconcile_for(&handles, Utc::now() + Duration::minutes(1), &[org])
        .await;
    assert_eq!(
        (report.ending, report.counts.checked),
        (Ending::Reconciled, 0)
    );
    let report = reconcile.reconcile_for(&handles, since(), &[org]).await;
    assert_eq!(
        report.ending,
        Ending::ProviderUnavailable,
        "changed since `since`"
    );
}
