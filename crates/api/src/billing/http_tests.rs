//! Billing reads over HTTP (4-04 S7) against the dedicated task PostgreSQL
//! of auth_ci.py: the catalog, the subscription screen with a live checkout,
//! a checkout past its expiry and the viewer's copy in `getUsage`. None of
//! these requests has a provider to call: the reads answer from rows only.
use crate::tenancy::usage_fixture::{Member, app, get, get_usage, member, organization, psql};
use crate::{dto, http};
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

/// A paid tier with a price, owned by these tests; the catalog lists it.
const PRICED_PLAN: &str = r#"
INSERT INTO public.plan (id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve,price_minor,currency)
VALUES ('billing-priced','Billing Priced',2000000,120,150,20000,200000,true,4900,'EUR') ON CONFLICT (id) DO NOTHING;
"#;

fn subscription_path(org: Uuid) -> String {
    format!("/api/v1/orgs/{}/subscription", dto::typeid("org", org))
}

fn checkout_path(org: Uuid, checkout: &str) -> String {
    format!("{}/checkouts/{checkout}", subscription_path(org))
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

/// A trial started a day ago, so the organization is `trialing`.
fn start_trial(org: Uuid) {
    psql(
        "postgres",
        &[("org", org.to_string())],
        "UPDATE public.organization SET trial_eligible=true,trial_started_at=date_trunc('hour',now())-interval '1 day' WHERE id=:'org';",
    );
}

/// A checkout row of `org`; `age` and `ttl` are SQL intervals.
fn checkout(org: Uuid, state: &str, age: &str, ttl: &str) -> String {
    let rows = psql(
        "postgres",
        &[
            ("org", org.to_string()),
            ("state", state.to_owned()),
            ("age", age.to_owned()),
            ("ttl", ttl.to_owned()),
        ],
        r#"
INSERT INTO public.checkout (organization_id,plan_id,state,provider,provider_session_ref,url,created_at,expires_at,terminal_at)
SELECT :'org','paid_1m',:'state','fake','fcs_test',
       CASE WHEN :'state'='pending' THEN 'https://fake-provider.test/checkout/fcs_test' END,
       now()-:'age'::interval,now()-:'age'::interval+:'ttl'::interval,
       CASE WHEN :'state'<>'pending' THEN now() END
RETURNING id \gset
SELECT 'checkout|' || :'id';
"#,
    );
    dto::typeid(
        "chk",
        Uuid::parse_str(&rows["checkout"]).expect("checkout id"),
    )
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn list_plans_hides_internal() {
    let app = app();
    let caller = member(&app, "catalog");
    psql("postgres", &[], PRICED_PLAN);
    let (router, _) = http::router(app);
    let (status, body) = get(&router, &caller, "/api/v1/plans").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    let ids: Vec<&str> = items
        .iter()
        .filter_map(|plan| plan["id"].as_str())
        .collect();
    assert!(!ids.contains(&"internal"), "{ids:?}");
    assert_eq!(ids.first(), Some(&"trial"), "smallest first: {ids:?}");
    for tier in ["paid_100k", "paid_1m", "paid_5m", "paid_10m"] {
        assert!(ids.contains(&tier), "{tier} in {ids:?}");
    }
    let trial = &items[0];
    assert!(trial.get("interval").is_none(), "{trial}");
    assert_eq!(trial["trusted_stop_point_events"], Value::Null);
    let paid = items
        .iter()
        .find(|plan| plan["id"] == "paid_1m")
        .expect("paid_1m");
    assert_eq!(
        *paid,
        json!({"id":"paid_1m","name":"paid_1m","included_events":1_000_000,
               "stop_point_events":1_200_000,"tolerance_events":20_000,
               "trusted_stop_point_events":1_500_000,"staging_limit_events":100_000,
               "overage":"none","self_serve":true,"price":null,"interval":"month"})
    );
    let priced = items
        .iter()
        .find(|plan| plan["id"] == "billing-priced")
        .expect("priced");
    assert_eq!(
        priced["price"],
        json!({"amount_minor":4900,"currency":"EUR"})
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn get_subscription_pending_from_live_checkout() {
    let app = app();
    let owner = member(&app, "owner");
    let org = organization(&owner, None);
    let admin = joined(&app, org, "admin");
    let viewer = joined(&app, org, "viewer");
    start_trial(org);
    let live = checkout(org, "pending", "1 minute", "1 hour");
    let (router, _) = http::router(app);
    let (status, body) = get(&router, &owner, &subscription_path(org)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["state"].as_str(), body["plan_id"].as_str()),
        (Some("pending"), Some("paid_1m"))
    );
    // The trial's labels stay: the checkout has not paid for anything yet.
    assert_eq!(body["ingest_allowed"], true);
    assert_eq!(body["ingest_stops_at"], body["trial_ends_at"]);
    assert_eq!(body["next_payment_at"], Value::Null);
    for caller in [&admin, &viewer] {
        let (status, body) = get(&router, caller, &subscription_path(org)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["code"], "insufficient_role", "{body}");
        let (status, _) = get(&router, caller, &checkout_path(org, &live)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    // Past `expires_at` the checkout no longer shapes the screen.
    psql(
        "postgres",
        &[("org", org.to_string())],
        "UPDATE public.checkout SET created_at=now()-interval '2 hours',expires_at=now()-interval '1 hour' WHERE organization_id=:'org';",
    );
    let (status, body) = get(&router, &owner, &subscription_path(org)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["state"].as_str(), body["plan_id"].as_str()),
        (Some("trialing"), Some("trial"))
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn get_checkout_expired_before_timer() {
    let app = app();
    let owner = member(&app, "owner");
    let org = organization(&owner, None);
    let other = organization(&owner, None);
    let stale = checkout(org, "pending", "2 hours", "1 hour");
    let foreign = checkout(other, "pending", "1 minute", "1 hour");
    let (router, _) = http::router(app);
    let (status, body) = get(&router, &owner, &checkout_path(org, &stale)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], stale.as_str());
    assert_eq!(
        (body["state"].as_str(), body["url"].clone()),
        (Some("expired"), Value::Null)
    );
    assert_eq!(body["error_code"], Value::Null);
    // Still `pending` in the table: the timer has not run, the reader decides.
    let rows = psql(
        "postgres",
        &[("org", org.to_string())],
        "SELECT 'state|' || state FROM public.checkout WHERE organization_id=:'org';",
    );
    assert_eq!(rows["state"], "pending");
    let (status, body) = get(&router, &owner, &checkout_path(other, &foreign)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "pending");
    assert_eq!(body["url"], "https://fake-provider.test/checkout/fcs_test");
    for missing in [
        foreign.clone(),
        dto::typeid("chk", Uuid::new_v4()),
        "chk_bad".into(),
    ] {
        let (status, body) = get(&router, &owner, &checkout_path(org, &missing)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}: {body}");
        assert_eq!(body["code"], "not_found", "{body}");
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn get_usage_has_no_price() {
    let app = app();
    let owner = member(&app, "owner");
    let viewer = member(&app, "viewer");
    let org = organization(&owner, Some(&viewer));
    let script = format!(
        r#"
BEGIN;
{PRICED_PLAN}
INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit)
VALUES (:'org',1,date_trunc('hour',now())-interval '2 hours',date_trunc('hour',now())-interval '2 hours','billing-priced',2000000,120,150,20000,200000);
INSERT INTO public.subscription (organization_id,plan_id,state,current_period_end,provider,provider_ref,scheduled_plan_id)
VALUES (:'org','billing-priced','active',now()+interval '20 days','fake','fsub_test','paid_1m');
COMMIT;
"#
    );
    psql("postgres", &[("org", org.to_string())], &script);
    let (router, _) = http::router(app);
    let (status, full) = get(&router, &owner, &subscription_path(org)).await;
    assert_eq!(status, StatusCode::OK, "{full}");
    assert_eq!(full["state"], "active");
    assert_eq!(full["price"], json!({"amount_minor":4900,"currency":"EUR"}));
    assert_eq!(full["next_payment_at"], full["current_period_end"]);
    assert_eq!(full["scheduled_plan_id"], "paid_1m");
    let (status, body) = get_usage(&router, &viewer, org).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let usage = &body["subscription"];
    assert_eq!(usage["state"], "active", "{usage}");
    assert_eq!(usage["ingest_allowed"], true, "{usage}");
    for hidden in ["price", "next_payment_at", "scheduled_plan_id", "plan_id"] {
        assert!(usage.get(hidden).is_none(), "{hidden} in {usage}");
    }
}
