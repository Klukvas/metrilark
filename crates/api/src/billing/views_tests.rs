//! The S1 DTO fixtures (`docs/contracts/fixtures/dto/{plans,subscription,
//! checkout}.json`) are what these views answer: every 200 case is rebuilt
//! from its stored rows and compared field for field.
use super::*;
use chrono::{DateTime, Utc};
use metrilark_storage::billing::ProviderFacts;
use metrilark_storage::tenancy::BillingState;
use uuid::Uuid;

fn fixture(name: &str) -> Value {
    let path = format!(
        "{}/../../docs/contracts/fixtures/dto/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(&path).expect("fixture")).expect("JSON")
}

fn cases(name: &str, operation: &str) -> Vec<Value> {
    fixture(name)["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .filter(|case| case["operation"] == operation && case["status"] == 200)
        .cloned()
        .collect()
}

fn time(value: &Value) -> Option<DateTime<Utc>> {
    value.as_str().map(|text| {
        DateTime::parse_from_rfc3339(text)
            .expect("date-time")
            .with_timezone(&Utc)
    })
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn price_of(value: &Value) -> Option<Price> {
    value.as_object().map(|money| Price {
        amount_minor: money["amount_minor"].as_i64().expect("amount"),
        currency: money["currency"].as_str().expect("currency").to_owned(),
    })
}

/// The stored rows a `Subscription` fixture was computed from.
fn stored(case: &Value) -> KeptData {
    let sub = &case["response"];
    let now = time(&case["request"]["now"]).expect("now");
    let live = text(&case["context"]["live_checkout"]["plan_id"]);
    let allowed = sub["ingest_allowed"] == true;
    // A live checkout leaves the labels of the state under it (D-7b).
    let state = match (&live, allowed) {
        (Some(_), true) => "trialing".to_owned(),
        (Some(_), false) => "none".to_owned(),
        (None, _) => text(&sub["state"]).expect("state"),
    };
    let stops = time(&sub["ingest_stops_at"]);
    let from = if allowed {
        Some(now - Duration::days(1))
    } else {
        stops.map(|at| at - Duration::days(1))
    };
    let implied = matches!(state.as_str(), "trialing" | "internal" | "none");
    KeptData {
        created_at: now - Duration::days(400),
        trial_started_at: time(&sub["trial_started_at"]),
        data_kept_at: time(&sub["data_kept_at"]),
        autodelete_warned_at: time(&case["context"]["autodelete_warned_at"]),
        provider: ProviderFacts {
            subscription_plan_id: text(&sub["plan_id"]).filter(|_| !implied && live.is_none()),
            scheduled_plan_id: text(&sub["scheduled_plan_id"]),
            live_checkout_plan_id: live,
            price: price_of(&sub["price"]),
        },
        billing: BillingState {
            billing_state: state,
            ingest_allowed_from: from,
            ingest_stops_at: stops,
            trial_available: sub["trial_available"] == true,
            past_due_since: time(&sub["past_due_since"]),
            current_period_end: time(&sub["current_period_end"]),
            cancel_at_period_end: sub["cancel_at_period_end"] == true,
            canceled_at: time(&sub["canceled_at"]),
            unpaid_since: time(&sub["unpaid_since"]),
        },
        server_now: now,
    }
}

#[test]
fn subscription_answers_every_fixture() {
    let cases = cases("subscription.json", "getSubscription");
    assert!(cases.len() >= 10, "fixture lost its cases");
    for case in cases {
        assert_eq!(
            subscription(&stored(&case)),
            case["response"],
            "{}",
            case["id"]
        );
    }
}

#[test]
fn subscription_hides_a_scheduled_plan_unless_paying() {
    let case = cases("subscription.json", "getSubscription")
        .into_iter()
        .find(|case| case["id"] == "sub-active-cancel-at-period-end")
        .expect("case");
    let mut kept = stored(&case);
    kept.provider.scheduled_plan_id = Some("paid_100k".into());
    kept.provider.price = Some(Price {
        amount_minor: 4900,
        currency: "EUR".into(),
    });
    let body = subscription(&kept);
    assert!(body["scheduled_plan_id"].is_null());
    assert!(body["next_payment_at"].is_null());
    assert_eq!(
        body["price"],
        json!({"amount_minor": 4900, "currency": "EUR"})
    );
}

#[test]
fn checkout_answers_every_fixture() {
    let cases = cases("checkout.json", "getCheckout");
    assert!(cases.len() >= 5, "fixture lost its cases");
    for case in cases {
        let body = &case["response"];
        let stored_state = text(&case["context"]["stored"]["state"]).expect("state");
        let raw = body["id"].as_str().expect("id");
        let view = CheckoutView {
            id: crate::dto::parse_id("chk", raw).expect("chk id"),
            plan_id: text(&body["plan_id"]).expect("plan"),
            // A pending row keeps its URL until the timer runs.
            url: (stored_state == "pending").then(|| {
                text(&body["url"]).unwrap_or_else(|| "https://fake.test/checkout/x".into())
            }),
            error_code: text(&body["error_code"]),
            state: stored_state,
            created_at: time(&body["created_at"]).expect("created"),
            expires_at: time(&case["context"]["stored"]["expires_at"]).expect("expires"),
            server_now: time(&case["request"]["now"]).expect("now"),
        };
        assert_eq!(checkout(&view), *body, "{}", case["id"]);
    }
}

#[test]
fn get_checkout_expired_before_timer() {
    let now = time(&json!("2026-12-15T10:00:00Z")).expect("now");
    let view = CheckoutView {
        id: Uuid::new_v4(),
        plan_id: "paid_1m".into(),
        state: "pending".into(),
        url: Some("https://fake.test/checkout/fcs_1".into()),
        error_code: None,
        created_at: now - Duration::hours(24),
        expires_at: now,
        server_now: now,
    };
    let body = checkout(&view);
    assert_eq!(
        (body["state"].as_str(), body["url"].is_null()),
        (Some("expired"), true)
    );
    let live = checkout(&CheckoutView {
        expires_at: now + Duration::seconds(1),
        ..view
    });
    assert_eq!(live["state"], "pending");
    assert_eq!(live["url"], "https://fake.test/checkout/fcs_1");
}

#[test]
fn plans_answer_the_catalog_fixture() {
    let cases = cases("plans.json", "listPlans");
    let items = cases[0]["response"]["items"].as_array().expect("items");
    for item in items {
        let included = item["included_events"].as_i64().expect("Q");
        let pct = |field: &str| {
            item[field]
                .as_i64()
                .map(|points| i32::try_from(points * 100 / included).expect("pct"))
        };
        let entry = CatalogEntry {
            id: text(&item["id"]).expect("id"),
            name: text(&item["name"]).expect("name"),
            included_events: Some(included),
            stop_point_pct: pct("stop_point_events"),
            trusted_stop_pct: pct("trusted_stop_point_events"),
            tolerance: item["tolerance_events"].as_i64(),
            staging_limit: item["staging_limit_events"].as_i64(),
            self_serve: item["self_serve"] == true,
            price: price_of(&item["price"]),
        };
        assert_eq!(plan(&entry), *item, "{}", item["id"]);
    }
}
