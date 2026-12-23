//! Quota and anomaly letters of 2-35 through the real cp_api (ADR-0004 п. 11):
//! one letter per threshold and window across two API instances, paid and
//! trial, the paid stop repeat, the anomaly letter, staging stops without
//! notice/outbox, and the subscription view from `organization_billing_state`.
//! The task lock really skips a second instance; a locked or deleting
//! organization fails or is skipped alone; anomalies without a window wait.
use super::super::{Person, World, keys, rule, settings};
use chrono::{DateTime, Utc};
use metrilark_control::authz::Role;
use metrilark_storage::quota_notices::{PgQuotaNotices, TASK_LOCK};
use sqlx::Connection as _;
use uuid::Uuid;

/// A paid tariff of this suite: 1 000 included events, stop at 120 %.
pub(crate) const PAID_PLAN: &str = "q235-paid";

pub(crate) struct QuotaOrg {
    pub org: Uuid,
    pub owner: Person,
    pub admin: Person,
    pub viewer: Person,
    pub projects: [Uuid; 2],
    pub window: DateTime<Utc>,
}

fn instance() -> PgQuotaNotices {
    PgQuotaNotices::new(&settings("cp_api"), keys()).expect("notice task")
}

async fn exec(w: &World, sql: &'static str, org: Uuid) {
    sqlx::query(sql).bind(org).execute(&w.db).await.expect(sql);
}

pub(crate) async fn paid_plan(w: &World) {
    let sql = "INSERT INTO public.plan (id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve) VALUES ('q235-paid','Q235',1000,120,150,200,10000,true) ON CONFLICT (id) DO NOTHING";
    sqlx::query(sql).execute(&w.db).await.expect("paid plan");
}

/// An organization with an owner, an admin, a viewer and two projects, on a
/// paid subscription or in its trial, and its current window from the view.
pub(crate) async fn quota_org(w: &World, label: &str, trial: bool) -> QuotaOrg {
    let owner = w.person(&format!("{label}-owner")).await;
    let org = w.organization(&owner).await;
    let admin = w.person(&format!("{label}-admin")).await;
    let viewer = w.person(&format!("{label}-viewer")).await;
    w.join(org, &admin, Role::Admin).await;
    w.join(org, &viewer, Role::Viewer).await;
    let mut projects = [Uuid::nil(); 2];
    for project in &mut projects {
        let sql = "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Shop','UTC') RETURNING id";
        *project = sqlx::query_scalar(sql)
            .bind(org)
            .fetch_one(&w.db)
            .await
            .expect("project");
    }
    if trial {
        // The trial version comes from the `organization_trial_version` trigger.
        exec(w, "UPDATE public.organization SET trial_eligible=true,trial_started_at=date_trunc('hour',now()-interval '2 days') WHERE id=$1", org).await;
    } else {
        subscribe(w, org).await;
    }
    let window = current_window(w, org).await.expect("current window");
    QuotaOrg {
        org,
        owner,
        admin,
        viewer,
        projects,
        window,
    }
}

async fn subscribe(w: &World, org: Uuid) {
    paid_plan(w).await;
    exec(w, "INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) VALUES ($1,1,date_trunc('hour',now()-interval '40 days'),now()-interval '40 days','q235-paid',1000,120,150,200,10000)", org).await;
    exec(w, "INSERT INTO public.subscription (organization_id,plan_id,state) VALUES ($1,'q235-paid','active')", org).await;
}

async fn current_window(w: &World, org: Uuid) -> Option<DateTime<Utc>> {
    let sql = "SELECT window_start FROM public.organization_plan_view WHERE organization_id=$1 AND window_start IS NOT NULL";
    sqlx::query_scalar(sql)
        .bind(org)
        .fetch_optional(&w.db)
        .await
        .expect("plan view")
}

/// What the sampler mirror would write: the billable split over both
/// projects and the stop flags of the window.
async fn mirror(w: &World, q: &QuotaOrg, billable: i64, flags: &[&str]) {
    let flags: Vec<String> = flags.iter().map(|f| (*f).to_owned()).collect();
    let sql = "INSERT INTO public.quota_state (organization_id,window_start,stop_state,seeded_epoch) VALUES ($1,$2,$3,1) ON CONFLICT (organization_id,window_start) DO UPDATE SET stop_state=EXCLUDED.stop_state,mirrored_at=now()";
    let state = sqlx::query(sql).bind(q.org).bind(q.window).bind(&flags);
    state.execute(&w.db).await.expect("quota_state");
    for (project, share) in [
        (q.projects[0], billable / 2),
        (q.projects[1], billable - billable / 2),
    ] {
        let sql = "INSERT INTO public.quota_state_project (organization_id,window_start,project_id,prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic) VALUES ($1,$2,$3,$4,$4,0,0,0,0) ON CONFLICT (organization_id,window_start,project_id) DO UPDATE SET prod_accepted=EXCLUDED.prod_accepted,prod_billable=EXCLUDED.prod_billable";
        let row = sqlx::query(sql)
            .bind(q.org)
            .bind(q.window)
            .bind(project)
            .bind(share);
        row.execute(&w.db).await.expect("quota_state_project");
    }
}

async fn kinds(w: &World, q: &QuotaOrg, person: &Person) -> Vec<String> {
    let letters = w.letters(q.org, person.id).await;
    letters.into_iter().map(|(kind, _)| kind).collect()
}

async fn notices(w: &World, q: &QuotaOrg) -> Vec<(String, bool)> {
    let sql = "SELECT threshold,repeat_after IS NOT NULL FROM public.quota_notice WHERE organization_id=$1 AND window_start=$2 ORDER BY first_sent_at,threshold";
    let rows = sqlx::query_as(sql).bind(q.org).bind(q.window);
    rows.fetch_all(&w.db).await.expect("notices")
}

/// Two API instances at once, then each again: whatever the lock lets
/// through, the window gets each due letter exactly once.
async fn both_instances() {
    let (first, second) = (instance(), instance());
    let (a, b) = tokio::join!(first.run(), second.run());
    a.expect("first instance");
    b.expect("second instance");
    first.run().await.expect("first again");
    second.run().await.expect("second again");
}

/// Fixture letters must not wait in front of later mail scenarios.
async fn cancel_letters(w: &World, q: &QuotaOrg) {
    let sql = "UPDATE public.notification_outbox SET state='cancelled' WHERE organization_id=$1 AND state IN ('pending','deferred','sending')";
    exec(w, sql, q.org).await;
}

pub(crate) async fn paid_thresholds_on_two_instances(w: &World) {
    let q = quota_org(w, "q235-paid", false).await;
    mirror(w, &q, 799, &[]).await;
    both_instances().await;
    assert!(notices(w, &q).await.is_empty(), "79.9 % owes nothing");
    mirror(w, &q, 800, &[]).await;
    both_instances().await;
    let eighty = vec!["quota.reached_80".to_owned()];
    assert_eq!(kinds(w, &q, &q.owner).await, eighty);
    assert_eq!(kinds(w, &q, &q.admin).await, eighty);
    assert!(
        kinds(w, &q, &q.viewer).await.is_empty(),
        "owners and admins only"
    );
    mirror(w, &q, 1000, &[]).await;
    both_instances().await;
    mirror(w, &q, 1200, &["stopped", "trusted_stopped"]).await;
    both_instances().await;
    let stopped = ["quota.reached_80", "quota.reached_100", "quota.stopped"];
    assert_eq!(kinds(w, &q, &q.owner).await, stopped);
    assert_eq!(kinds(w, &q, &q.admin).await, stopped);
    let rows = notices(w, &q).await;
    let expected = [("80", false), ("100", false), ("stop", true)];
    assert_eq!(rows, expected.map(|(t, r)| (t.to_owned(), r)));
    // The single repeat: due once its time passed, never a third letter.
    let sql = "UPDATE public.quota_notice SET repeat_after=now()-interval '1 second' WHERE organization_id=$1 AND threshold='stop'";
    exec(w, sql, q.org).await;
    both_instances().await;
    let repeated = [stopped.as_slice(), &["quota.stopped"]].concat();
    assert_eq!(kinds(w, &q, &q.owner).await, repeated);
    assert_eq!(kinds(w, &q, &q.admin).await, repeated);
    assert_eq!(notices(w, &q).await[2], ("stop".to_owned(), false));
    both_instances().await;
    assert_eq!(kinds(w, &q, &q.owner).await, repeated, "one repeat only");
    cancel_letters(w, &q).await;
}

pub(crate) async fn trial_stop_is_its_hundred_letter(w: &World) {
    let q = quota_org(w, "q235-trial", true).await;
    mirror(w, &q, 80_000, &[]).await;
    both_instances().await;
    mirror(w, &q, 100_000, &["stopped", "trusted_stopped"]).await;
    both_instances().await;
    let expected = ["quota.reached_80", "quota.trial_stopped"];
    assert_eq!(kinds(w, &q, &q.owner).await, expected);
    assert_eq!(kinds(w, &q, &q.admin).await, expected);
    let rows: Vec<String> = notices(w, &q).await.into_iter().map(|(t, _)| t).collect();
    assert_eq!(rows, ["80", "100"], "no separate stop row for a trial");
    cancel_letters(w, &q).await;
}

/// A staging stop is a banner from the flag: no notice, letter or outbox row,
/// and the flag survives the pass and a restarted task. A production
/// threshold reached at the same time still gets its letter.
pub(crate) async fn staging_stop_writes_nothing(w: &World) {
    let q = quota_org(w, "q235-staging", false).await;
    mirror(w, &q, 100, &["staging_stopped"]).await;
    both_instances().await;
    instance().run().await.expect("restarted task");
    assert!(notices(w, &q).await.is_empty());
    for person in [&q.owner, &q.admin, &q.viewer] {
        assert!(kinds(w, &q, person).await.is_empty(), "no outbox row");
    }
    let sql = "SELECT stop_state FROM public.quota_state WHERE organization_id=$1";
    let flags: Vec<String> = sqlx::query_scalar(sql)
        .bind(q.org)
        .fetch_one(&w.db)
        .await
        .expect("flags");
    assert_eq!(flags, ["staging_stopped"], "the banner flag stays");
    mirror(w, &q, 800, &["staging_stopped"]).await;
    both_instances().await;
    assert_eq!(kinds(w, &q, &q.owner).await, ["quota.reached_80"]);
    let rows: Vec<String> = notices(w, &q).await.into_iter().map(|(t, _)| t).collect();
    assert_eq!(rows, ["80"]);
    cancel_letters(w, &q).await;
}

async fn anomaly(w: &World, project: Uuid, hours_ago: i32, kind: &str) {
    let sql = "INSERT INTO public.quota_anomaly (project_id,hour_utc,kind,value) VALUES ($1,date_trunc('hour',now())-$2*interval '1 hour',$3,7)";
    let row = sqlx::query(sql).bind(project).bind(hours_ago).bind(kind);
    row.execute(&w.db).await.expect("anomaly");
}

async fn unnotified(w: &World, q: &QuotaOrg) -> i64 {
    let sql = "SELECT count(*) FROM public.quota_anomaly a JOIN public.project p ON p.id=a.project_id WHERE p.organization_id=$1 AND a.notified_at IS NULL";
    sqlx::query_scalar(sql)
        .bind(q.org)
        .fetch_one(&w.db)
        .await
        .expect("unnotified")
}

/// Anomalies of two projects: one letter to the owner, rows marked in the
/// same pass; a later anomaly of the window is marked without a letter.
pub(crate) async fn anomaly_letter_once(w: &World) {
    let q = quota_org(w, "q235-anomaly", false).await;
    anomaly(w, q.projects[0], 3, "billable_spike").await;
    anomaly(w, q.projects[1], 2, "bot_share").await;
    both_instances().await;
    assert_eq!(kinds(w, &q, &q.owner).await, ["quota.anomaly"]);
    assert!(kinds(w, &q, &q.admin).await.is_empty(), "owners only");
    assert!(kinds(w, &q, &q.viewer).await.is_empty());
    let sql = "SELECT project_id FROM public.notification_outbox WHERE organization_id=$1 AND kind='quota.anomaly'";
    let named: Option<Uuid> = sqlx::query_scalar(sql)
        .bind(q.org)
        .fetch_one(&w.db)
        .await
        .expect("anomaly letter");
    assert_eq!(named, Some(q.projects[0]), "the earliest anomaly's project");
    assert_eq!(unnotified(w, &q).await, 0);
    let rows: Vec<String> = notices(w, &q).await.into_iter().map(|(t, _)| t).collect();
    assert_eq!(rows, ["anomaly"]);
    anomaly(w, q.projects[1], 1, "billable_spike").await;
    both_instances().await;
    assert_eq!(unnotified(w, &q).await, 0);
    assert_eq!(
        kinds(w, &q, &q.owner).await,
        ["quota.anomaly"],
        "one per window"
    );
    cancel_letters(w, &q).await;
}

/// `keepOrganizationData` answers with the billing view, not the 1-05 stub.
pub(crate) async fn keep_data_reads_billing_state(w: &World) {
    for (trial, state, plan) in [(false, "active", Some(PAID_PLAN)), (true, "trialing", None)] {
        let q = quota_org(
            w,
            if trial {
                "q235-keep-trial"
            } else {
                "q235-keep-paid"
            },
            trial,
        )
        .await;
        let kept = w
            .tenancy
            .keep_data(&q.owner.digest, rule("keepOrganizationData"), q.org)
            .await
            .expect("keep data");
        assert_eq!(kept.billing.billing_state, state);
        assert_eq!(kept.provider.subscription_plan_id.as_deref(), plan);
        assert!(
            kept.billing
                .ingest_allowed_from
                .is_some_and(|from| from <= kept.server_now)
        );
        assert!(kept.data_kept_at.is_some());
        if trial {
            assert_eq!(
                kept.billing.ingest_stops_at,
                kept.trial_started_at
                    .map(|t| t + chrono::Duration::days(30))
            );
        } else {
            assert!(kept.billing.ingest_stops_at.is_none());
            assert!(!kept.billing.cancel_at_period_end);
        }
    }
}

/// A second instance finds the task lock taken and does nothing at all; the
/// pass runs once the lock is free again.
pub(crate) async fn second_instance_skips_while_locked(w: &World) {
    let q = quota_org(w, "q235-skip", false).await;
    mirror(w, &q, 800, &[]).await;
    let mut holder = w.db.acquire().await.expect("lock holder");
    let sql = "SELECT pg_advisory_lock($1)";
    sqlx::query(sql)
        .bind(TASK_LOCK)
        .execute(&mut *holder)
        .await
        .expect("hold the task lock");
    let skipped = instance().run().await.expect("skipped pass");
    assert!(skipped.skipped, "the lock, not the primary key, stops it");
    assert_eq!(skipped.notices, 0);
    assert!(notices(w, &q).await.is_empty());
    let sql = "SELECT pg_advisory_unlock($1)";
    sqlx::query(sql)
        .bind(TASK_LOCK)
        .execute(&mut *holder)
        .await
        .expect("release the task lock");
    drop(holder);
    let run = instance().run().await.expect("pass after the lock");
    assert!(!run.skipped);
    assert_eq!(kinds(w, &q, &q.owner).await, ["quota.reached_80"]);
    cancel_letters(w, &q).await;
}

/// An organization row held by a lifecycle transaction fails that
/// organization alone within its lock timeout; a deleting one gets neither a
/// letter nor a notice row; the others get their letters and the pass ends.
pub(crate) async fn locked_and_deleting_organizations(w: &World) {
    let free = quota_org(w, "q235-free", false).await;
    let locked = quota_org(w, "q235-locked", false).await;
    let deleting = quota_org(w, "q235-deleting", false).await;
    for q in [&free, &locked, &deleting] {
        mirror(w, q, 800, &[]).await;
    }
    exec(
        w,
        "UPDATE public.organization SET lifecycle_state='deleting.scheduled' WHERE id=$1",
        deleting.org,
    )
    .await;
    let mut lifecycle = w.db.acquire().await.expect("lifecycle session");
    let mut held = lifecycle.begin().await.expect("lifecycle transaction");
    let sql = "SELECT id FROM public.organization WHERE id=$1 FOR UPDATE";
    sqlx::query(sql)
        .bind(locked.org)
        .execute(&mut *held)
        .await
        .expect("hold the organization row");
    let run = tokio::time::timeout(std::time::Duration::from_secs(20), instance().run())
        .await
        .expect("the pass ends while the row is held")
        .expect("pass");
    assert!(run.failed >= 1, "the locked organization failed: {run:?}");
    assert_eq!(kinds(w, &free, &free.owner).await, ["quota.reached_80"]);
    assert!(notices(w, &locked).await.is_empty(), "rolled back");
    assert!(kinds(w, &locked, &locked.owner).await.is_empty());
    held.rollback().await.expect("release the row");
    drop(lifecycle);
    instance().run().await.expect("retry");
    assert_eq!(kinds(w, &locked, &locked.owner).await, ["quota.reached_80"]);
    assert!(
        notices(w, &deleting).await.is_empty(),
        "no row while deleting"
    );
    for person in [&deleting.owner, &deleting.admin] {
        assert!(kinds(w, &deleting, person).await.is_empty(), "no letter");
    }
    for q in [&free, &locked] {
        cancel_letters(w, q).await;
    }
}

/// A credit that lifted the stop before the repeat was due: no repeat letter,
/// and the repeat stays scheduled in case admission stops the window again.
pub(crate) async fn lifted_stop_is_not_repeated(w: &World) {
    let q = quota_org(w, "q235-lifted", false).await;
    mirror(w, &q, 1200, &["stopped", "trusted_stopped"]).await;
    both_instances().await;
    let stopped = ["quota.reached_80", "quota.reached_100", "quota.stopped"];
    assert_eq!(kinds(w, &q, &q.owner).await, stopped);
    let sql = "UPDATE public.quota_notice SET repeat_after=now()-interval '1 second' WHERE organization_id=$1 AND threshold='stop'";
    exec(w, sql, q.org).await;
    mirror(w, &q, 1200, &[]).await;
    both_instances().await;
    assert_eq!(kinds(w, &q, &q.owner).await, stopped, "no repeat");
    assert_eq!(notices(w, &q).await[2], ("stop".to_owned(), true));
    cancel_letters(w, &q).await;
}

/// An active organization without a window may still owe the letter: its
/// anomalies stay unmarked and get it once the window appears.
pub(crate) async fn anomaly_waits_for_a_window(w: &World) {
    let owner = w.person("q235-windowless-owner").await;
    let org = w.organization(&owner).await;
    let sql = "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Shop','UTC') RETURNING id";
    let project: Uuid = sqlx::query_scalar(sql)
        .bind(org)
        .fetch_one(&w.db)
        .await
        .expect("project");
    assert_eq!(current_window(w, org).await, None, "fixture has no window");
    anomaly(w, project, 2, "bot_share").await;
    both_instances().await;
    let sql =
        "SELECT count(*) FROM public.quota_anomaly WHERE project_id=$1 AND notified_at IS NULL";
    let waiting = |w: &World| {
        let db = w.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .bind(project)
                .fetch_one(&db)
                .await
                .expect("waiting anomalies")
        }
    };
    assert_eq!(waiting(w).await, 1, "not marked without a window");
    assert!(w.letters(org, owner.id).await.is_empty());
    subscribe(w, org).await;
    both_instances().await;
    assert_eq!(waiting(w).await, 0);
    let letters: Vec<String> = w
        .letters(org, owner.id)
        .await
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    assert_eq!(letters, ["quota.anomaly"]);
    exec(w, "UPDATE public.notification_outbox SET state='cancelled' WHERE organization_id=$1 AND state IN ('pending','deferred','sending')", org).await;
}

/// A closed paid window snapshot as the ledger task writes it, `months_ago`
/// calendar months before the current one, `billable` against Q = 1 000.
async fn closed_window(w: &World, org: Uuid, months_ago: i32, plan: &str, billable: i64) {
    let sql = "INSERT INTO public.quota_window_close (organization_id,window_start,window_end,plan_id,included_events,billable_units,over_100) SELECT $1,m-$2*interval '1 month',m-($2-1)*interval '1 month',$3,1000,$4,$4>1000 FROM (SELECT date_trunc('month',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' AS m) t";
    let row = sqlx::query(sql)
        .bind(org)
        .bind(months_ago)
        .bind(plan)
        .bind(billable);
    row.execute(&w.db).await.expect("quota_window_close");
}

/// A closed snapshot over 100 % for `[m - from, m - to)`, `m` the current
/// month start: fixed offsets, so the windows sit where the case needs them
/// whatever the date.
async fn closed_span(w: &World, org: Uuid, from: &str, to: &str) {
    let sql = "INSERT INTO public.quota_window_close (organization_id,window_start,window_end,plan_id,included_events,billable_units,over_100) SELECT $1,m-$2::interval,m-$3::interval,$4,1000,1500,true FROM (SELECT date_trunc('month',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' AS m) t";
    let row = sqlx::query(sql)
        .bind(org)
        .bind(from)
        .bind(to)
        .bind(PAID_PLAN);
    row.execute(&w.db).await.expect("quota_window_close span");
}

/// Snapshots the upgrade read still sees (inside the 62-day bound).
async fn visible_closes(w: &World, org: Uuid) -> i64 {
    let sql = "SELECT count(*) FROM public.quota_window_close WHERE organization_id=$1 AND window_end>now()-interval '62 days'";
    sqlx::query_scalar(sql)
        .bind(org)
        .fetch_one(&w.db)
        .await
        .expect("visible closes")
}

/// The table itself refuses a snapshot of a plan without a paid window.
async fn assert_close_refused(w: &World, org: Uuid, plan: &str) {
    let sql = "INSERT INTO public.quota_window_close (organization_id,window_start,window_end,plan_id,included_events,billable_units,over_100) VALUES ($1,now()-interval '60 days',now()-interval '30 days',$2,100000,200000,true)";
    let refused = sqlx::query(sql).bind(org).bind(plan).execute(&w.db).await;
    let error = refused.expect_err("no snapshot for this plan");
    let constraint = error
        .as_database_error()
        .and_then(|db| db.constraint().map(str::to_owned));
    assert_eq!(
        constraint.as_deref(),
        Some("quota_window_close_plan_id_check"),
        "{plan}: {error}"
    );
}

async fn upgrade_rows(w: &World, org: Uuid) -> Vec<DateTime<Utc>> {
    let sql = "SELECT window_start FROM public.quota_notice WHERE organization_id=$1 AND threshold='upgrade_suggest' ORDER BY window_start";
    sqlx::query_scalar(sql)
        .bind(org)
        .fetch_all(&w.db)
        .await
        .expect("upgrade rows")
}

async fn month_start(w: &World, months_ago: i32) -> DateTime<Utc> {
    let sql = "SELECT (date_trunc('month',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')-$1*interval '1 month'";
    sqlx::query_scalar(sql)
        .bind(months_ago)
        .fetch_one(&w.db)
        .await
        .expect("month start")
}

/// Two adjacent closed windows above 100 % on one plan: one letter to the
/// owners and admins, keyed by the second window, on two instances and
/// again on later passes.
pub(crate) async fn upgrade_suggested_once_per_pair(w: &World) {
    let q = quota_org(w, "q311-upgrade", false).await;
    closed_window(w, q.org, 2, PAID_PLAN, 1500).await;
    closed_window(w, q.org, 1, PAID_PLAN, 1001).await;
    both_instances().await;
    instance().run().await.expect("later pass");
    let suggested = ["quota.upgrade_suggest"];
    assert_eq!(kinds(w, &q, &q.owner).await, suggested);
    assert_eq!(kinds(w, &q, &q.admin).await, suggested);
    assert!(
        kinds(w, &q, &q.viewer).await.is_empty(),
        "owners and admins only"
    );
    assert_eq!(upgrade_rows(w, q.org).await, [month_start(w, 1).await]);
    cancel_letters(w, &q).await;
}

/// No letter: the plan changed between the windows (an upgrade through the
/// plan interface), the organization is already on another plan than the
/// pair's, the latest window is under 100 %, the windows are not adjacent,
/// or the organization is being deleted. A trial or `internal` window has
/// no snapshot at all: the table refuses one.
pub(crate) async fn upgrade_not_suggested(w: &World) {
    let sql = "INSERT INTO public.plan (id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve) VALUES ('q311-bigger','Q311',5000,120,150,200,10000,true) ON CONFLICT (id) DO NOTHING";
    sqlx::query(sql).execute(&w.db).await.expect("bigger plan");
    let upgraded = quota_org(w, "q311-upgraded", false).await;
    closed_window(w, upgraded.org, 2, PAID_PLAN, 1500).await;
    closed_window(w, upgraded.org, 1, "q311-bigger", 1500).await;
    let under = quota_org(w, "q311-under", false).await;
    closed_window(w, under.org, 3, PAID_PLAN, 1500).await;
    closed_window(w, under.org, 2, PAID_PLAN, 1500).await;
    closed_window(w, under.org, 1, PAID_PLAN, 1000).await;
    let moved = quota_org(w, "q311-moved", false).await;
    closed_window(w, moved.org, 2, PAID_PLAN, 1500).await;
    closed_window(w, moved.org, 1, PAID_PLAN, 1500).await;
    exec(w, "INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) VALUES ($1,2,date_trunc('hour',now()-interval '1 hour'),now()-interval '1 hour','q311-bigger',5000,120,150,200,10000)", moved.org).await;
    // A one-day gap well inside the bound: both snapshots are read, so the
    // adjacency check is what refuses the pair.
    let gap = quota_org(w, "q311-gap", false).await;
    closed_span(w, gap.org, "1 month", "15 days").await;
    closed_span(w, gap.org, "14 days", "0 days").await;
    assert_eq!(visible_closes(w, gap.org).await, 2, "both windows read");
    let deleting = quota_org(w, "q311-deleting", false).await;
    closed_window(w, deleting.org, 2, PAID_PLAN, 1500).await;
    closed_window(w, deleting.org, 1, PAID_PLAN, 1500).await;
    exec(
        w,
        "UPDATE public.organization SET lifecycle_state='deleting.scheduled' WHERE id=$1",
        deleting.org,
    )
    .await;
    let trial = quota_org(w, "q311-trial", true).await;
    assert_close_refused(w, trial.org, "trial").await;
    let internal = quota_org(w, "q311-internal", false).await;
    assert_close_refused(w, internal.org, "internal").await;
    both_instances().await;
    for q in [
        &upgraded, &moved, &under, &gap, &deleting, &trial, &internal,
    ] {
        assert!(upgrade_rows(w, q.org).await.is_empty(), "no upgrade row");
        for person in [&q.owner, &q.admin] {
            assert!(kinds(w, q, person).await.is_empty(), "no letter");
        }
    }
}
