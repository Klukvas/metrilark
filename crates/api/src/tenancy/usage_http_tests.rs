//! `getUsage` over HTTP (ticket 3-11 S2): admission, the three window
//! cases (the windowless one after a trial and after a canceled
//! subscription), the sealed total and freshness, the refused invariant and
//! the 503 of a read that runs out of time.
use super::usage_fixture::{
    TableLock, app, assert_invariant_logged, epoch, get_usage, get_usage_logged, member,
    organization, psql, seconds, uuid,
};
use crate::{dto, http};
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

const PAID_PLAN: &str = r#"
INSERT INTO public.plan (id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve)
VALUES ('usage-paid','Usage Paid',1000000,120,150,20000,100000,true) ON CONFLICT (id) DO NOTHING;
"#;

fn zero_counts() -> Value {
    json!({"accepted":0,"billable":0,"trusted_billable":0,"bot":0,"staging":0,"diagnostic":0})
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn usage_admission_hides_foreign_missing_and_deleted_organizations() {
    let app = app();
    let owner = member(&app, "owner");
    let viewer = member(&app, "viewer");
    let home = organization(&owner, Some(&viewer));
    let foreign = organization(&owner, None);
    let deleted = organization(&owner, Some(&viewer));
    let deleting = organization(&owner, Some(&viewer));
    psql(
        "postgres",
        &[
            ("deleted", deleted.to_string()),
            ("deleting", deleting.to_string()),
        ],
        "UPDATE public.organization SET lifecycle_state='deleted' WHERE id=:'deleted';
         UPDATE public.organization SET lifecycle_state='deleting.scheduled' WHERE id=:'deleting';",
    );
    let (router, _) = http::router(app);

    let (status, body) = get_usage(&router, &viewer, home).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for hidden in [foreign, Uuid::new_v4(), deleted] {
        let (status, body) = get_usage(&router, &viewer, hidden).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["code"], "not_member", "{body}");
    }
    let (status, body) = get_usage(&router, &viewer, deleting).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "organization_deleting", "{body}");
}

/// A live trial: window, plan and credits of the trial, deleted and
/// `deleting.*` projects, clamped rows, stop flags, the sealed total of
/// production billable hours, then 500 for a mirror row without a project.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn usage_of_a_trial_window_and_its_refused_invariant() {
    let app = app();
    let owner = member(&app, "owner");
    let viewer = member(&app, "viewer");
    let org = organization(&owner, Some(&viewer));
    let rows = psql(
        "postgres",
        &[("org", org.to_string())],
        r#"
BEGIN;
UPDATE public.organization SET trial_eligible=true,trial_started_at=date_trunc('hour',now())-interval '1 day' WHERE id=:'org';
SELECT trial_started_at AS start FROM public.organization WHERE id=:'org' \gset
INSERT INTO public.project (organization_id,name,timezone) VALUES (:'org','Usage site','Etc/UTC') RETURNING id AS live \gset
INSERT INTO public.project (organization_id,name,timezone,lifecycle_state) VALUES (:'org','Usage leaving','Etc/UTC','deleting.scheduled') RETURNING id AS leaving \gset
INSERT INTO public.project (organization_id,name,timezone,lifecycle_state) VALUES (:'org',NULL,'Etc/UTC','deleted') RETURNING id AS gone \gset
INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES (:'live','production',true) RETURNING id AS prod \gset
INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES (:'live','staging',false) RETURNING id AS stage \gset
INSERT INTO public.quota_state (organization_id,window_start,stop_state,seeded_epoch,mirrored_at)
VALUES (:'org',:'start',ARRAY['staging_stopped'],1,now()-interval '30 seconds');
INSERT INTO public.quota_state_project (organization_id,window_start,project_id,prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic) VALUES
  (:'org',:'start',:'live',900,700,100,200,50,5),
  (:'org',:'start',:'leaving',300,250,0,50,0,0),
  (:'org',:'start',:'gone',-40,-40,0,0,10,0);
INSERT INTO public.plan_window_credit (organization_id,window_start,units,actor) VALUES (:'org',:'start',500,'usage-test');
INSERT INTO public.quota_mirror_flush (instance_id,flushed_at) VALUES ('usage-test',now())
ON CONFLICT (instance_id) DO UPDATE SET flushed_at=now();
INSERT INTO public.usage_ledger (organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units) VALUES
  (:'org',:'prod','production','public_browser','billable',1,:'start'::timestamptz+interval '1 hour',70),
  (:'org',:'prod','production','trusted_server','billable',1,:'start'::timestamptz+interval '2 hours',30),
  (:'org',:'prod','production','public_browser','bot',1,:'start'::timestamptz+interval '1 hour',500),
  (:'org',:'stage','staging','public_browser','billable',1,:'start'::timestamptz+interval '1 hour',1000),
  (:'org',:'prod','production','public_browser','billable',1,:'start'::timestamptz-interval '1 hour',9999);
INSERT INTO public.usage_adjustment (organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref) VALUES
  (:'org',:'prod','production','public_browser','billable',1,:'start'::timestamptz+interval '3 hours',date_trunc('month',:'start'::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC',7,'late','fixture','usage-test','{}'),
  (:'org',:'prod','production','public_browser','billable',1,:'start'::timestamptz+interval '3 hours',:'start',-2,'correction','fixture','usage-test','{}'),
  (:'org',:'prod','production','public_browser','bot',1,:'start'::timestamptz+interval '3 hours',:'start',100,'late','fixture','usage-test','{}'),
  (:'org',:'stage','staging','public_browser','billable',1,:'start'::timestamptz+interval '3 hours',:'start',100,'late','fixture','usage-test','{}'),
  (:'org',:'prod','production','public_browser','billable',1,NULL,:'start',1000,'credit','fixture','usage-test','{}');
COMMIT;
SELECT 'live|' || :'live';
SELECT 'leaving|' || :'leaving';
SELECT 'gone|' || :'gone';
SELECT 'start|' || extract(epoch FROM :'start'::timestamptz)::bigint;
SELECT 'mirrored|' || extract(epoch FROM date_trunc('second',mirrored_at))::bigint FROM public.quota_state WHERE organization_id=:'org';
SELECT 'sealed_until|' || coalesce(extract(epoch FROM sealed_until)::bigint::text,'none') FROM (SELECT max(sealed_until) AS sealed_until FROM public.ledger_cursor) c;
"#,
    );
    let (router, _) = http::router(app);
    let (status, body) = get_usage(&router, &viewer, org).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let start = epoch(&rows, "start");
    assert_eq!(body["window"]["kind"], "trial", "{body}");
    assert_eq!(seconds(&body["window"]["start"]), start);
    assert_eq!(seconds(&body["window"]["end"]), start + 30 * 86_400);
    assert_eq!(
        body["plan"],
        json!({"id":"trial","name":"trial","included_events":100000,"stop_point_events":100000,
               "tolerance_events":4000,"trusted_stop_point_events":null,
               "staging_limit_events":10000,"overage":"none"})
    );
    assert_eq!(body["credits"], 500);
    let mut expected = vec![
        (
            uuid(&rows, "live"),
            json!("Usage site"),
            false,
            json!({"accepted":900,"billable":700,"trusted_billable":100,"bot":200,"staging":50,"diagnostic":5}),
        ),
        (
            uuid(&rows, "leaving"),
            json!("Usage leaving"),
            false,
            json!({"accepted":300,"billable":250,"trusted_billable":0,"bot":50,"staging":0,"diagnostic":0}),
        ),
        (
            uuid(&rows, "gone"),
            Value::Null,
            true,
            json!({"accepted":0,"billable":0,"trusted_billable":0,"bot":0,"staging":10,"diagnostic":0}),
        ),
    ];
    expected.sort_by_key(|(id, ..)| *id);
    let expected: Vec<Value> = expected
        .into_iter()
        .map(|(id, name, deleted, counts)| {
            json!({"project_id":dto::typeid("prj",id),"name":name,"deleted":deleted,"counts":counts})
        })
        .collect();
    assert_eq!(body["by_project"], json!(expected), "ordered by project_id");
    assert_eq!(
        body["counts"],
        json!({"accepted":1200,"billable":950,"trusted_billable":100,"bot":250,"staging":60,"diagnostic":5}),
        "the org total is the sum of the clamped rows"
    );
    assert_eq!(
        body["stop_state"],
        json!({"stopped":false,"trusted_stopped":false,"staging_stopped":true})
    );
    assert_eq!(seconds(&body["updated_at"]), epoch(&rows, "mirrored"));
    assert_eq!(body["stale"], false);
    assert_eq!(body["sealed"]["billable"], 70 + 30 + 7 - 2);
    match rows["sealed_until"].as_str() {
        "none" => assert_eq!(body["sealed"]["until"], Value::Null),
        _ => assert_eq!(
            seconds(&body["sealed"]["until"]),
            epoch(&rows, "sealed_until")
        ),
    }
    let subscription = &body["subscription"];
    assert_eq!(subscription["state"], "trialing");
    assert_eq!(subscription["ingest_allowed"], true);
    assert_eq!(subscription["past_due_since"], Value::Null);
    assert_eq!(subscription["auto_deletion_at"], Value::Null);
    assert_eq!(
        seconds(&subscription["ingest_stops_at"]),
        start + 30 * 86_400
    );
    assert_eq!(
        subscription.as_object().map(|fields| fields.len()),
        Some(5),
        "{subscription}"
    );

    // The schema keeps every mirror row tied to a project of the
    // organization; a live project the screen cannot name is the reachable
    // form of a row without a project label.
    psql(
        "postgres",
        &[("org", org.to_string())],
        r#"
INSERT INTO public.project (organization_id,name,timezone) VALUES (:'org',NULL,'Etc/UTC') RETURNING id AS nameless \gset
INSERT INTO public.quota_state_project (organization_id,window_start,project_id,prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic)
SELECT :'org',trial_started_at,:'nameless',1,1,0,0,0,0 FROM public.organization WHERE id=:'org';
"#,
    );
    let (status, body, events) = get_usage_logged(&router, &viewer, org).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["code"], "internal_error", "no partial screen: {body}");
    assert_invariant_logged(&events);
}

/// «Окна нет» (metering.md, m3-04): an expired trial counts its last window
/// while that window overlaps this calendar month, never the rows of the
/// month itself; flags are false, `sealed` covers the month. The trial
/// window starts on an hour, so in the first hour of a month it cannot both
/// have ended and overlap the month: the zeros branch then runs here, and
/// always in `usage_without_a_window_after_a_trial_of_last_month`.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn usage_without_a_window_counts_the_last_window_of_this_month() {
    let app = app();
    let owner = member(&app, "owner");
    let viewer = member(&app, "viewer");
    let org = organization(&owner, Some(&viewer));
    let rows = psql(
        "postgres",
        &[("org", org.to_string())],
        r#"
BEGIN;
UPDATE public.organization SET trial_eligible=true,trial_started_at=date_trunc('hour',now())-interval '30 days' WHERE id=:'org';
SELECT trial_started_at AS start, date_trunc('month',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' AS month FROM public.organization WHERE id=:'org' \gset
INSERT INTO public.project (organization_id,name,timezone) VALUES (:'org','Usage after trial','Etc/UTC') RETURNING id AS live \gset
INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES (:'live','production',true) RETURNING id AS prod \gset
INSERT INTO public.quota_state (organization_id,window_start,stop_state,seeded_epoch,mirrored_at)
VALUES (:'org',:'start',ARRAY['stopped'],1,now()-interval '2 days');
INSERT INTO public.quota_state_project (organization_id,window_start,project_id,prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic)
VALUES (:'org',:'start',:'live',40,30,10,10,3,2);
INSERT INTO public.quota_state (organization_id,window_start,stop_state,seeded_epoch,mirrored_at)
SELECT :'org',:'month',ARRAY['stopped'],1,now() WHERE :'month'::timestamptz<>:'start'::timestamptz;
INSERT INTO public.quota_state_project (organization_id,window_start,project_id,prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic)
SELECT :'org',:'month',:'live',999,999,999,0,0,0 WHERE :'month'::timestamptz<>:'start'::timestamptz;
INSERT INTO public.quota_mirror_flush (instance_id,flushed_at) VALUES ('usage-test',now())
ON CONFLICT (instance_id) DO UPDATE SET flushed_at=now();
INSERT INTO public.usage_ledger (organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units) VALUES
  (:'org',:'prod','production','public_browser','billable',1,:'month',11),
  (:'org',:'prod','production','public_browser','billable',1,:'month'::timestamptz-interval '1 hour',500);
COMMIT;
SELECT 'live|' || :'live';
SELECT 'overlaps|' || (:'start'::timestamptz+interval '30 days'>:'month'::timestamptz)::text;
SELECT 'flushed|' || extract(epoch FROM date_trunc('second',max(flushed_at)))::bigint FROM public.quota_mirror_flush;
"#,
    );
    let (router, _) = http::router(app);
    let (status, body) = get_usage(&router, &viewer, org).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["window"], Value::Null);
    assert_eq!(body["plan"], Value::Null);
    assert_eq!(body["credits"], 0);
    if rows["overlaps"] == "true" {
        let counts = json!({"accepted":40,"billable":30,"trusted_billable":10,"bot":10,"staging":3,"diagnostic":2});
        assert_eq!(body["counts"], counts, "{body}");
        assert_eq!(
            body["by_project"],
            json!([{"project_id":dto::typeid("prj",uuid(&rows,"live")),"name":"Usage after trial","deleted":false,"counts":counts}])
        );
    } else {
        assert_eq!(body["counts"], zero_counts(), "{body}");
        assert_eq!(body["by_project"], json!([]));
    }
    assert_eq!(
        body["stop_state"],
        json!({"stopped":false,"trusted_stopped":false,"staging_stopped":false}),
        "the state row of a past window is not this window's"
    );
    assert_eq!(seconds(&body["updated_at"]), epoch(&rows, "flushed"));
    assert_eq!(body["sealed"]["billable"], 11, "the current calendar month");
    assert_eq!(body["subscription"]["state"], "none");
    assert_eq!(body["subscription"]["ingest_allowed"], false);
}

/// «Окна нет» after a subscription canceled in the middle of this month
/// (the m3-04 example): the view's `has_paid_window` makes the last window
/// this calendar month, so its rows count; the canceled state opens no
/// window. The cancel instant is halfway between the month start and now,
/// so the case holds on any date.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn usage_without_a_window_after_a_subscription_canceled_this_month() {
    let app = app();
    let owner = member(&app, "owner");
    let viewer = member(&app, "viewer");
    let org = organization(&owner, Some(&viewer));
    let script = format!(
        r#"
BEGIN;
{PAID_PLAN}
SELECT date_trunc('month',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' AS month \gset
SELECT :'month'::timestamptz+(now()-:'month'::timestamptz)/2 AS canceled \gset
INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit)
VALUES (:'org',1,:'month'::timestamptz-interval '40 days',:'month'::timestamptz-interval '40 days','usage-paid',1000000,120,150,20000,100000);
INSERT INTO public.subscription (organization_id,plan_id,state,canceled_at,current_period_end)
VALUES (:'org','usage-paid','canceled',:'canceled',:'canceled'::timestamptz+interval '10 days');
INSERT INTO public.project (organization_id,name,timezone) VALUES (:'org','Usage canceled site','Etc/UTC') RETURNING id AS live \gset
INSERT INTO public.quota_state (organization_id,window_start,stop_state,seeded_epoch,mirrored_at)
VALUES (:'org',:'month',ARRAY['stopped'],1,now());
INSERT INTO public.quota_state_project (organization_id,window_start,project_id,prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic)
VALUES (:'org',:'month',:'live',9,8,6,1,0,0);
COMMIT;
SELECT 'live|' || :'live';
SELECT 'paid_window|' || bool_and(last_window_start=:'month'::timestamptz AND window_start IS NULL)::text
FROM public.organization_plan_view WHERE organization_id=:'org';
"#
    );
    let rows = psql("postgres", &[("org", org.to_string())], &script);
    assert_eq!(
        rows["paid_window"], "true",
        "the view's last window is this month"
    );
    let (router, _) = http::router(app);
    let (status, body) = get_usage(&router, &viewer, org).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["window"], Value::Null, "{body}");
    assert_eq!(body["plan"], Value::Null);
    let counts =
        json!({"accepted":9,"billable":8,"trusted_billable":6,"bot":1,"staging":0,"diagnostic":0});
    assert_eq!(body["counts"], counts, "{body}");
    assert_eq!(
        body["by_project"],
        json!([{"project_id":dto::typeid("prj",uuid(&rows,"live")),"name":"Usage canceled site","deleted":false,"counts":counts}])
    );
    assert_eq!(
        body["stop_state"],
        json!({"stopped":false,"trusted_stopped":false,"staging_stopped":false}),
        "flags belong to a window"
    );
    assert_eq!(body["subscription"]["state"], "canceled");
    assert_eq!(body["subscription"]["ingest_allowed"], false);
}

/// «Окна нет» after a trial that ended before this month: its 30-day
/// window does not overlap the month, so the screen shows zeros, neither
/// the trial's rows nor the month's.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn usage_without_a_window_after_a_trial_of_last_month() {
    let app = app();
    let owner = member(&app, "owner");
    let viewer = member(&app, "viewer");
    let org = organization(&owner, Some(&viewer));
    let rows = psql(
        "postgres",
        &[("org", org.to_string())],
        r#"
BEGIN;
SELECT date_trunc('month',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' AS month \gset
UPDATE public.organization SET trial_eligible=true,trial_started_at=:'month'::timestamptz-interval '30 days 1 hour' WHERE id=:'org';
SELECT trial_started_at AS start FROM public.organization WHERE id=:'org' \gset
INSERT INTO public.project (organization_id,name,timezone) VALUES (:'org','Usage old trial','Etc/UTC') RETURNING id AS live \gset
INSERT INTO public.quota_state (organization_id,window_start,stop_state,seeded_epoch,mirrored_at) VALUES
  (:'org',:'start',ARRAY[]::text[],1,now()-interval '2 days'),
  (:'org',:'month',ARRAY[]::text[],1,now());
INSERT INTO public.quota_state_project (organization_id,window_start,project_id,prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic) VALUES
  (:'org',:'start',:'live',40,30,10,0,0,0),
  (:'org',:'month',:'live',999,999,999,0,0,0);
COMMIT;
SELECT 'trial_window|' || bool_or(last_window_start=:'start'::timestamptz)::text
FROM public.organization_plan_view WHERE organization_id=:'org';
"#,
    );
    assert_eq!(
        rows["trial_window"], "true",
        "the view's last window is the trial"
    );
    let (router, _) = http::router(app);
    let (status, body) = get_usage(&router, &viewer, org).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["window"], Value::Null, "{body}");
    assert_eq!(body["counts"], zero_counts(), "{body}");
    assert_eq!(body["by_project"], json!([]));
    assert_eq!(body["subscription"]["state"], "none");
}

/// A usage read that outlives its statement timeout answers 503
/// `temporarily_unavailable`, not 500: another session holds the ledger
/// adjustments table, as the projects snapshot test pauses its reader.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn usage_read_past_its_statement_timeout_is_unavailable() {
    let app = app();
    let owner = member(&app, "owner");
    let org = organization(&owner, None);
    let (router, _) = http::router(app);
    let lock = TableLock::hold("usage_adjustment");
    let (status, body) = get_usage(&router, &owner, org).await;
    drop(lock);
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "temporarily_unavailable", "{body}");
    let (status, body) = get_usage(&router, &owner, org).await;
    assert_eq!(status, StatusCode::OK, "served again once released: {body}");
}

/// An active subscription: the calendar month and the plan version
/// admission counts by, with the overage policy in events.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn usage_of_a_paid_calendar_month() {
    let app = app();
    let owner = member(&app, "owner");
    let viewer = member(&app, "viewer");
    let org = organization(&owner, Some(&viewer));
    let script = format!(
        r#"
BEGIN;
{PAID_PLAN}
INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit)
VALUES (:'org',1,date_trunc('hour',now())-interval '2 hours',date_trunc('hour',now())-interval '2 hours','usage-paid',1000000,120,150,20000,100000);
INSERT INTO public.subscription (organization_id,plan_id,state) VALUES (:'org','usage-paid','active');
INSERT INTO public.project (organization_id,name,timezone) VALUES (:'org','Usage paid site','Etc/UTC') RETURNING id AS live \gset
SELECT date_trunc('month',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' AS month \gset
INSERT INTO public.quota_state (organization_id,window_start,stop_state,seeded_epoch,mirrored_at)
VALUES (:'org',:'month',ARRAY[]::text[],1,now());
INSERT INTO public.quota_state_project (organization_id,window_start,project_id,prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic)
VALUES (:'org',:'month',:'live',5,4,1,1,0,0);
COMMIT;
SELECT 'month|' || extract(epoch FROM :'month'::timestamptz)::bigint;
SELECT 'next|' || extract(epoch FROM :'month'::timestamptz+interval '1 month')::bigint;
"#
    );
    let rows = psql("postgres", &[("org", org.to_string())], &script);
    let (router, _) = http::router(app);
    let (status, body) = get_usage(&router, &viewer, org).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["window"]["kind"], "calendar_month", "{body}");
    assert_eq!(seconds(&body["window"]["start"]), epoch(&rows, "month"));
    assert_eq!(seconds(&body["window"]["end"]), epoch(&rows, "next"));
    assert_eq!(
        body["plan"],
        json!({"id":"usage-paid","name":"Usage Paid","included_events":1000000,
               "stop_point_events":1200000,"tolerance_events":20000,
               "trusted_stop_point_events":1500000,"staging_limit_events":100000,"overage":"none"})
    );
    assert_eq!(body["counts"]["billable"], 4);
    assert_eq!(
        body["stop_state"],
        json!({"stopped":false,"trusted_stopped":false,"staging_stopped":false}),
        "no flag raised"
    );
    assert_eq!(body["subscription"]["state"], "active");
    assert_eq!(body["subscription"]["ingest_allowed"], true);
}

/// `stale` follows the newest flush of any instance (N-23): every flush older
/// than five minutes is stale, one fresh flush is enough.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn usage_is_stale_while_every_mirror_flush_is_old() {
    let app = app();
    let owner = member(&app, "owner");
    let org = organization(&owner, None);
    let rows = psql(
        "postgres",
        &[],
        r#"
INSERT INTO public.quota_mirror_flush (instance_id,flushed_at) VALUES ('usage-test',now())
ON CONFLICT (instance_id) DO NOTHING;
UPDATE public.quota_mirror_flush SET flushed_at=least(flushed_at,now()-interval '6 minutes');
SELECT 'flushed|' || extract(epoch FROM date_trunc('second',max(flushed_at)))::bigint FROM public.quota_mirror_flush;
"#,
    );
    let (router, _) = http::router(app);
    let (status, body) = get_usage(&router, &owner, org).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["stale"], true, "{body}");
    assert_eq!(seconds(&body["updated_at"]), epoch(&rows, "flushed"));
    assert_eq!(body["window"], Value::Null, "no trial, no subscription");
    assert_eq!(body["counts"], zero_counts());
    assert_eq!(body["sealed"]["billable"], 0);

    psql(
        "postgres",
        &[],
        "UPDATE public.quota_mirror_flush SET flushed_at=now() WHERE instance_id='usage-test';",
    );
    let (_, body) = get_usage(&router, &owner, org).await;
    assert_eq!(body["stale"], false, "{body}");
}
