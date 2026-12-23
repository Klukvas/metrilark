//! The subscription timer against the task PostgreSQL (4-04 S10): the
//! state table of ADR-0004 п. 2а with the `unpaid_since` it materializes,
//! the stale checkout, the day-60 letter, the system auto-deletion with its
//! cap, and the restore pause. Time is moved by shifting the stored marks
//! against one anchor; nothing waits. Every pass is scoped to the test's own
//! organizations: the database is shared with the other suites.
use crate::http;
use crate::tenancy::usage_fixture::{Member, app, get, member, organization, psql, settings};
use chrono::{DateTime, DurationRound, TimeDelta, Utc};
use metrilark_storage::billing::{PgSubscriptionTimers, TimerRun};
use serde_json::Value;
use std::collections::HashMap;
use uuid::Uuid;

const DAY: i64 = 86_400;

/// A paid version of `paid_1m` after the trial's version 1, with its
/// limits five days before the anchor.
const PAID_VERSION: &str = "INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit)
SELECT :'org',2,date_trunc('hour',:'t0'::timestamptz-interval '5 days'),:'t0'::timestamptz-interval '5 days',id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit FROM public.plan WHERE id='paid_1m';";

/// A trial that ran from 40 to 10 days before the anchor.
const TRIAL_ENDED: &str = "UPDATE public.organization SET trial_eligible=true,created_at=:'t0'::timestamptz-interval '50 days',trial_started_at=:'t0'::timestamptz-interval '40 days' WHERE id=:'org';";

/// An organization that was never owed a trial, created `days` before the
/// anchor: it is unpaid from its creation.
fn never_trial(days: i64) -> String {
    format!(
        "UPDATE public.organization SET trial_eligible=false,created_at=:'t0'::timestamptz-interval '{days} days' WHERE id=:'org';"
    )
}

/// A `paid_1m` subscription row of the test provider with `columns` set
/// (`state` first) from the SQL `values`.
fn subscription(columns: &str, values: &str) -> String {
    format!(
        "INSERT INTO public.subscription (organization_id,plan_id,provider,provider_ref,{columns}) VALUES (:'org','paid_1m','test','sub_' || replace(:'org','-',''),{values});"
    )
}

/// The hour the marks are shifted from: a trial starts on the hour, so
/// every expected moment is a whole offset from it.
fn anchor() -> DateTime<Utc> {
    Utc::now()
        .duration_trunc(TimeDelta::hours(1))
        .expect("hour")
}

fn timers(app: &http::App) -> PgSubscriptionTimers {
    PgSubscriptionTimers::new(&settings("cp_api"), app.keys.clone()).expect("timers")
}

async fn pass(app: &http::App, organizations: &[Uuid]) -> TimerRun {
    timers(app)
        .run_for(organizations)
        .await
        .expect("timer pass")
}

/// Runs `script` as the superuser with `:'org'` and `:'t0'` bound.
fn seed(org: Uuid, t0: DateTime<Utc>, script: &str) -> HashMap<String, String> {
    psql(
        "postgres",
        &[("org", org.to_string()), ("t0", t0.to_rfc3339())],
        script,
    )
}

/// Unix seconds of a `name|value` line, `-` for NULL.
fn moment(rows: &HashMap<String, String>, name: &str) -> Option<i64> {
    let value = rows
        .get(name)
        .unwrap_or_else(|| panic!("{name} missing: {rows:?}"));
    (value != "-").then(|| value.parse().expect("epoch seconds"))
}

/// The view's labels and the organization's marks, as Unix seconds.
fn labels(org: Uuid) -> HashMap<String, String> {
    let epoch =
        |column: &str| format!("coalesce(floor(extract(epoch from {column}))::bigint::text,'-')");
    psql(
        "postgres",
        &[("org", org.to_string())],
        &format!(
            "SELECT 'state|' || billing_state FROM public.organization_billing_state WHERE organization_id=:'org';
SELECT 'allowed|' || {} FROM public.organization_billing_state WHERE organization_id=:'org';
SELECT 'stops|' || {} FROM public.organization_billing_state WHERE organization_id=:'org';
SELECT 'unpaid|' || {} FROM public.organization WHERE id=:'org';
SELECT 'warned|' || {} FROM public.organization WHERE id=:'org';
SELECT 'lifecycle|' || lifecycle_state FROM public.organization WHERE id=:'org';",
            epoch("ingest_allowed_from"),
            epoch("ingest_stops_at"),
            epoch("unpaid_since"),
            epoch("autodelete_warned_at"),
        ),
    )
}

/// `getSubscription` of `org` as its owner.
async fn screen(app: &http::App, owner: &Member, org: Uuid) -> Value {
    let router = http::router(app.clone()).0;
    let path = format!(
        "/api/v1/orgs/{}/subscription",
        crate::dto::typeid("org", org)
    );
    let (status, body) = get(&router, owner, &path).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    body
}

fn screen_moment(body: &Value, field: &str) -> Option<i64> {
    body[field]
        .as_str()
        .map(|_| crate::tenancy::usage_fixture::seconds(&body[field]))
}

/// The recipients of `kind` letters of `org`, in user id order.
fn letters(org: Uuid, kind: &str) -> Vec<Uuid> {
    let rows = psql(
        "postgres",
        &[("org", org.to_string()), ("kind", kind.to_owned())],
        "SELECT 'to|' || coalesce(string_agg(user_id::text,',' ORDER BY user_id),'') FROM public.notification_outbox WHERE organization_id=:'org' AND kind=:'kind';",
    );
    rows["to"]
        .split(',')
        .filter(|id| !id.is_empty())
        .map(|id| Uuid::parse_str(id).expect("user id"))
        .collect()
}

/// A member of `org` with `role`, added straight into the membership table.
fn joined(app: &http::App, org: Uuid, role: &str) -> Member {
    let person = member(app, role);
    psql(
        "postgres",
        &[
            ("org", org.to_string()),
            ("user", person.user_id.to_string()),
            ("role", role.to_owned()),
        ],
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES (:'org',:'user',:'role');",
    );
    person
}

/// One row of the state table: the seed, then what the view, the timer and
/// the screen show, as seconds from the anchor (`None` = NULL).
struct StateRow {
    name: &'static str,
    script: String,
    state: &'static str,
    allowed: Option<i64>,
    stops: Option<i64>,
    unpaid: Option<i64>,
    auto_deletion: Option<i64>,
}

fn state_rows() -> Vec<StateRow> {
    let row = |name, script: String, state, allowed, stops, unpaid, auto_deletion| StateRow {
        name,
        script,
        state,
        allowed,
        stops,
        unpaid,
        auto_deletion,
    };
    let eligible = |created: i64, started: Option<i64>| {
        format!(
            "UPDATE public.organization SET trial_eligible=true,created_at=:'t0'::timestamptz-interval '{created} days',trial_started_at={} WHERE id=:'org';",
            started.map_or("NULL".to_owned(), |days| format!(
                "date_trunc('hour',:'t0'::timestamptz)-interval '{days} days'"
            ))
        )
    };
    let paid = |columns: &str, values: &str| {
        format!(
            "{TRIAL_ENDED}\n{PAID_VERSION}\n{}",
            subscription(columns, values)
        )
    };
    let t = |offset: &str| format!(":'t0'::timestamptz{offset}");
    vec![
        row(
            "none: trial not started yet",
            eligible(10, None),
            "none",
            None,
            None,
            None,
            None,
        ),
        row(
            "none: no project in 30 days",
            eligible(31, None),
            "none",
            None,
            None,
            Some(-DAY),
            Some(89 * DAY),
        ),
        row(
            "none: trial not owed",
            never_trial(5),
            "none",
            None,
            None,
            Some(-5 * DAY),
            Some(85 * DAY),
        ),
        row(
            "trialing",
            eligible(20, Some(10)),
            "trialing",
            Some(-10 * DAY),
            Some(20 * DAY),
            None,
            None,
        ),
        row(
            "trial ended without payment",
            TRIAL_ENDED.to_owned(),
            "none",
            Some(-40 * DAY),
            Some(-10 * DAY),
            Some(-10 * DAY),
            Some(80 * DAY),
        ),
        row(
            "pending gives no rights",
            format!(
                "{TRIAL_ENDED}\nINSERT INTO public.checkout (organization_id,plan_id,provider,provider_session_ref,url,created_at,expires_at) VALUES (:'org','paid_1m','test','cs_live','https://provider.test/checkout/cs_live',now(),now()+interval '1 day');"
            ),
            "none",
            Some(-40 * DAY),
            Some(-10 * DAY),
            Some(-10 * DAY),
            Some(80 * DAY),
        ),
        row(
            "active",
            paid(
                "state,current_period_end",
                &format!("'active',{}", t("+interval '25 days'")),
            ),
            "active",
            Some(-5 * DAY),
            None,
            None,
            None,
        ),
        row(
            "active, cancel at period end, before the end",
            paid(
                "state,current_period_end,cancel_at_period_end",
                &format!("'active',{},true", t("+interval '5 days'")),
            ),
            "active",
            Some(-5 * DAY),
            Some(5 * DAY),
            None,
            None,
        ),
        row(
            "active, cancel at period end, after the end",
            paid(
                "state,current_period_end,cancel_at_period_end",
                &format!("'active',{},true", t("-interval '3 days'")),
            ),
            "active",
            Some(-5 * DAY),
            Some(-3 * DAY),
            Some(-3 * DAY),
            Some(87 * DAY),
        ),
        row(
            "past_due within 14 days",
            paid(
                "state,past_due_since,current_period_end",
                &format!(
                    "'past_due',{},{}",
                    t("-interval '10 days'"),
                    t("+interval '20 days'")
                ),
            ),
            "past_due",
            Some(-5 * DAY),
            Some(4 * DAY),
            None,
            None,
        ),
        row(
            "past_due 14 days and 1 second",
            paid(
                "state,past_due_since,current_period_end",
                &format!(
                    "'past_due',{},{}",
                    t("-interval '14 days 1 second'"),
                    t("+interval '20 days'")
                ),
            ),
            "past_due",
            Some(-5 * DAY),
            Some(-1),
            Some(-1),
            Some(90 * DAY - 1),
        ),
        row(
            "canceled: the earlier of canceled_at and the period end",
            paid(
                "state,canceled_at,current_period_end",
                &format!(
                    "'canceled',{},{}",
                    t("-interval '2 days'"),
                    t("+interval '10 days'")
                ),
            ),
            "canceled",
            Some(-5 * DAY),
            Some(-2 * DAY),
            Some(-2 * DAY),
            Some(88 * DAY),
        ),
        row(
            "canceled after past_due, canceled first",
            paid(
                "state,past_due_since,canceled_at,current_period_end",
                &format!(
                    "'canceled',{},{},{}",
                    t("-interval '20 days'"),
                    t("-interval '8 days'"),
                    t("+interval '10 days'")
                ),
            ),
            "canceled",
            Some(-5 * DAY),
            Some(-8 * DAY),
            Some(-8 * DAY),
            Some(82 * DAY),
        ),
        row(
            "canceled after past_due, grace ends first",
            paid(
                "state,past_due_since,canceled_at,current_period_end",
                &format!(
                    "'canceled',{},{},{}",
                    t("-interval '20 days'"),
                    t("-interval '2 days'"),
                    t("+interval '10 days'")
                ),
            ),
            "canceled",
            Some(-5 * DAY),
            Some(-6 * DAY),
            Some(-6 * DAY),
            Some(84 * DAY),
        ),
        row(
            "internal: never unpaid",
            format!(
                "{}\nINSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id) VALUES (:'org',1,date_trunc('hour',:'t0'::timestamptz)-interval '10 days',date_trunc('hour',:'t0'::timestamptz)-interval '10 days','internal');",
                never_trial(100)
            ),
            "internal",
            Some(-10 * DAY),
            None,
            None,
            None,
        ),
        row(
            "keep data moves the count, not the mark",
            format!(
                "{}\nUPDATE public.organization SET data_kept_at=:'t0'::timestamptz-interval '1 day' WHERE id=:'org';",
                never_trial(5)
            ),
            "none",
            None,
            None,
            Some(-5 * DAY),
            Some(89 * DAY),
        ),
        row(
            "a paying organization's stale mark is cleared",
            format!(
                "{}\nUPDATE public.organization SET unpaid_since=:'t0'::timestamptz-interval '30 days' WHERE id=:'org';",
                paid(
                    "state,current_period_end",
                    &format!("'active',{}", t("+interval '25 days'"))
                )
            ),
            "active",
            Some(-5 * DAY),
            None,
            None,
            None,
        ),
    ]
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn subscription_state_table() {
    let app = app();
    let owner = member(&app, "timer-states");
    let t0 = anchor();
    let at = |offset: Option<i64>| offset.map(|seconds| t0.timestamp() + seconds);
    for row in state_rows() {
        let org = organization(&owner, None);
        seed(org, t0, &row.script);
        let run = pass(&app, &[org]).await;
        assert_eq!(run.failed, 0, "{}", row.name);
        let labels = labels(org);
        assert_eq!(labels["state"], row.state, "{}", row.name);
        assert_eq!(
            moment(&labels, "allowed"),
            at(row.allowed),
            "{}: allowed",
            row.name
        );
        assert_eq!(
            moment(&labels, "stops"),
            at(row.stops),
            "{}: stops",
            row.name
        );
        assert_eq!(
            moment(&labels, "unpaid"),
            at(row.unpaid),
            "{}: unpaid",
            row.name
        );
        let body = screen(&app, &owner, org).await;
        assert_eq!(
            screen_moment(&body, "auto_deletion_at"),
            at(row.auto_deletion),
            "{}: {body}",
            row.name
        );
        assert_eq!(
            screen_moment(&body, "unpaid_since"),
            at(row.unpaid),
            "{}",
            row.name
        );
        if row.name == "pending gives no rights" {
            assert_eq!(body["state"], "pending", "{body}");
            assert_eq!(body["ingest_allowed"], false, "{body}");
        }
        // A second pass finds nothing left to write.
        let again = pass(&app, &[org]).await;
        assert_eq!(again.unpaid_marked, 0, "{}", row.name);
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn timer_expires_a_stale_pending_checkout() {
    let app = app();
    let owner = member(&app, "timer-checkout");
    let org = organization(&owner, None);
    let t0 = anchor();
    seed(
        org,
        t0,
        "UPDATE public.organization SET trial_eligible=true,created_at=now()-interval '2 days',trial_started_at=date_trunc('hour',now())-interval '1 day' WHERE id=:'org';
INSERT INTO public.checkout (organization_id,plan_id,provider,provider_session_ref,url,created_at,expires_at)
VALUES (:'org','paid_1m','test','cs_stale','https://provider.test/checkout/cs_stale',now()-interval '25 hours',now()-interval '1 hour');",
    );
    assert_eq!(screen(&app, &owner, org).await["state"], "trialing");
    let run = pass(&app, &[org]).await;
    assert_eq!(run.checkouts_expired, 1);
    let row = seed(
        org,
        t0,
        "SELECT 'row|' || state || ':' || (url IS NULL) || ':' || (terminal_at IS NOT NULL) FROM public.checkout WHERE organization_id=:'org';",
    );
    assert_eq!(row["row"], "expired:true:true");
    // The subscription is what it was before the checkout.
    assert_eq!(screen(&app, &owner, org).await["state"], "trialing");
    assert_eq!(pass(&app, &[org]).await.checkouts_expired, 0);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn autodelete_day60_letter_once_per_cycle() {
    const WARNING: &str = "organization.auto_deletion_warning";
    let app = app();
    let owner = member(&app, "timer-day60");
    let org = organization(&owner, None);
    let second = joined(&app, org, "owner");
    joined(&app, org, "admin");
    let mut owners = vec![owner.user_id, second.user_id];
    owners.sort();
    let t0 = anchor();
    seed(org, t0, &never_trial(59));
    assert_eq!(pass(&app, &[org]).await.warned, 0, "day 59");
    assert!(letters(org, WARNING).is_empty());
    seed(org, t0, &never_trial(61));
    assert_eq!(pass(&app, &[org]).await.warned, 1, "day 61");
    assert_eq!(letters(org, WARNING), owners, "one letter to every owner");
    assert_eq!(pass(&app, &[org]).await.warned, 0, "once per cycle");
    assert_eq!(letters(org, WARNING).len(), 2);
    // «Keep data» after the letter opens a new cycle; its day 60 writes again.
    seed(
        org,
        t0,
        &format!(
            "{}\nUPDATE public.organization SET data_kept_at=:'t0'::timestamptz-interval '61 days',autodelete_warned_at=:'t0'::timestamptz-interval '70 days' WHERE id=:'org';",
            never_trial(200)
        ),
    );
    assert_eq!(pass(&app, &[org]).await.warned, 1, "new cycle");
    assert_eq!(letters(org, WARNING).len(), 4);

    // A missed day 60 gets one letter later; deletion waits 30 days after it.
    let late = organization(&owner, None);
    seed(late, t0, &never_trial(85));
    assert_eq!(pass(&app, &[late]).await.warned, 1, "day 85");
    assert_eq!(letters(late, WARNING), vec![owner.user_id]);
    let warned = moment(&labels(late), "warned").expect("warned");
    let body = screen(&app, &owner, late).await;
    assert_eq!(
        screen_moment(&body, "auto_deletion_at"),
        Some(warned + 30 * DAY),
        "day 115: {body}"
    );
    // Day 100 of the cycle: the letter is 15 days old, nothing is scheduled.
    seed(
        late,
        t0,
        &format!(
            "{}\nUPDATE public.organization SET autodelete_warned_at=:'t0'::timestamptz-interval '15 days' WHERE id=:'org';",
            never_trial(100)
        ),
    );
    let run = pass(&app, &[late]).await;
    assert_eq!((run.warned, run.scheduled), (0, 0), "day 100");
    assert_eq!(labels(late)["lifecycle"], "active");
    // Day 115: 30 days after the letter.
    seed(
        late,
        t0,
        &format!(
            "{}\nUPDATE public.organization SET autodelete_warned_at=:'t0'::timestamptz-interval '30 days' WHERE id=:'org';",
            never_trial(115)
        ),
    );
    assert_eq!(pass(&app, &[late]).await.scheduled, 1, "day 115");
    assert_eq!(labels(late)["lifecycle"], "deleting.scheduled");
}

/// Due by every rule: never owed a trial, 100 days old, warned 40 days ago.
fn due(org: Uuid, t0: DateTime<Utc>) {
    seed(
        org,
        t0,
        &format!(
            "{}\nUPDATE public.organization SET autodelete_warned_at=:'t0'::timestamptz-interval '40 days' WHERE id=:'org';",
            never_trial(100)
        ),
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn autodelete_system_schedule_rechecks_and_caps_run() {
    const SCHEDULED: &str = "organization.auto_deletion_scheduled";
    let app = app();
    let owner = member(&app, "timer-day90");
    let t0 = anchor();
    let organizations: Vec<Uuid> = (0..21).map(|_| organization(&owner, None)).collect();
    for org in &organizations {
        due(*org, t0);
    }
    let run = pass(&app, &organizations).await;
    assert_eq!(
        (run.scheduled, run.deferred, run.failed),
        (20, 1, 0),
        "{run:?}"
    );
    let scheduled: Vec<Uuid> = organizations
        .iter()
        .copied()
        .filter(|org| labels(*org)["lifecycle"] == "deleting.scheduled")
        .collect();
    assert_eq!(scheduled.len(), 20);
    for org in &scheduled {
        let job = seed(
            *org,
            t0,
            "SELECT 'job|' || state || ':' || (requested_by IS NULL) FROM public.deletion_job WHERE organization_id=:'org' AND kind='organization';
SELECT 'audit|' || count(*) FROM public.audit_event WHERE organization_id=:'org' AND action='organization.auto_deletion_scheduled' AND actor_kind='system';",
        );
        assert_eq!(
            job["job"], "deleting.scheduled:true",
            "requested by the system"
        );
        assert_eq!(job["audit"], "1");
        assert_eq!(
            letters(*org, SCHEDULED),
            vec![owner.user_id],
            "the letter of the timer"
        );
    }
    // The 21st waits for the next pass.
    let run = pass(&app, &organizations).await;
    assert_eq!((run.scheduled, run.deferred), (1, 0), "{run:?}");

    // The function's own recheck: a live pending checkout keeps a due
    // organization, and the pass counts it as not due, not as a failure.
    let paying = organization(&owner, None);
    due(paying, t0);
    seed(
        paying,
        t0,
        "INSERT INTO public.checkout (organization_id,plan_id,provider,provider_session_ref,url,created_at,expires_at) VALUES (:'org','paid_1m','test','cs_paying','https://provider.test/checkout/cs_paying',now(),now()+interval '1 day');",
    );
    let run = pass(&app, &[paying]).await;
    assert_eq!(
        (run.scheduled, run.not_due, run.failed),
        (0, 1, 0),
        "{run:?}"
    );
    assert_eq!(labels(paying)["lifecycle"], "active");
    assert!(letters(paying, SCHEDULED).is_empty());
}

/// A `maintenance_pause` row of `job`; removed again even when the test
/// fails, because the row is global to the shared test database.
struct Pause(&'static str);
impl Pause {
    fn set(job: &'static str) -> Self {
        psql(
            "postgres",
            &[("job", job.to_owned())],
            "INSERT INTO public.maintenance_pause (job,reason) VALUES (:'job','4-04 S10 test') ON CONFLICT DO NOTHING;",
        );
        Self(job)
    }
}
impl Drop for Pause {
    fn drop(&mut self) {
        psql(
            "postgres",
            &[("job", self.0.to_owned())],
            "DELETE FROM public.maintenance_pause WHERE job=:'job' AND reason='4-04 S10 test';",
        );
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn subscription_timers_idle_under_maintenance_pause() {
    let app = app();
    let owner = member(&app, "timer-pause");
    let t0 = anchor();
    let org = organization(&owner, None);
    seed(
        org,
        t0,
        &format!(
            "{}\nINSERT INTO public.checkout (organization_id,plan_id,provider,provider_session_ref,url,created_at,expires_at) VALUES (:'org','paid_1m','test','cs_paused','https://provider.test/checkout/cs_paused',now()-interval '25 hours',now()-interval '1 hour');",
            never_trial(61)
        ),
    );
    let due_org = organization(&owner, None);
    due(due_org, t0);
    let both = [org, due_org];
    for job in ["billing_timers", "all"] {
        let _pause = Pause::set(job);
        let run = pass(&app, &both).await;
        assert_eq!(
            run,
            TimerRun {
                paused: true,
                ..TimerRun::default()
            },
            "{job}"
        );
        let state = seed(
            org,
            t0,
            "SELECT 'checkout|' || state FROM public.checkout WHERE organization_id=:'org';",
        );
        assert_eq!(state["checkout"], "pending", "{job}");
        assert_eq!(moment(&labels(org), "unpaid"), None, "{job}");
        assert_eq!(moment(&labels(org), "warned"), None, "{job}");
        assert_eq!(labels(due_org)["lifecycle"], "active", "{job}");
    }
    // Another pause does not hold the timers.
    let _other = Pause::set("retention");
    let run = pass(&app, &both).await;
    assert_eq!(
        (run.checkouts_expired, run.warned, run.scheduled),
        (1, 1, 1),
        "{run:?}"
    );
}
