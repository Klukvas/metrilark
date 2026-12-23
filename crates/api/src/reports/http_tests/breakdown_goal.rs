//! 3-10 S4: `getBreakdownReport` with `goal_id` (consilium 3-10 Q3).
//!
//! The rows are always read raw: wholly before `raw_floor_date` the request
//! is 422 `raw_not_retained` without ClickHouse, and it is admitted as
//! `report_class` raw (429 with every heavy raw slot taken). Live: golden 26's day today
//! and a built (aggregate) day yesterday, both read raw.

use super::foreign_tz_goal::build_day;
use super::overview_goal::{
    create_goal, fixture_ids, raw_event_at, write_golden_26_day, write_raw,
};
use super::{
    Fixture, app, app_with_optional_live_ch, breakdown_path, json_response, seed, seed_raw_floor,
    urlencoding_lite,
};
use crate::http;
use axum::http::{Method, StatusCode};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use metrilark_query::set_clock;
use serde_json::{Value, json};
use uuid::Uuid;

const TODAY: &str = "environment=production&from=2026-11-11&to=2026-11-11";
const YESTERDAY: &str = "environment=production&from=2026-11-10&to=2026-11-10";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()
}

async fn get(
    router: &axum::Router,
    fixture: &Fixture,
    dimension: &str,
    query: &str,
) -> (StatusCode, Value) {
    let path = breakdown_path(&fixture.home_org, &fixture.project, dimension, query);
    let (status, body, _) = json_response(router, Method::GET, &path, &fixture.viewer).await;
    (status, body)
}

fn with_goal(base: &str, goal: &str) -> String {
    format!("{base}&goal_id={goal}")
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn breakdown_goal_refusals_come_before_clickhouse() {
    let app = app();
    let fixture = seed(&app);
    let queue = app.report_queue.clone();
    let (router, _) = http::router(app);
    set_clock(Some(now()));
    let goal = create_goal(
        &router,
        &fixture,
        json!({"name": "Signup", "match": {"type": "event", "name": "signup"}}),
    )
    .await;
    seed_raw_floor(&fixture, "2026-11-05");

    // Wholly before raw_floor_date: the goal makes every day raw → 422
    // before ClickHouse; the same breakdown without a goal reads aggregates
    // (503 here, ClickHouse is absent).
    let old = "environment=production&from=2026-11-01&to=2026-11-04";
    let (status, body) = get(&router, &fixture, "path", &with_goal(old, &goal)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "raw_not_retained", "{body}");
    assert!(body["details"]["allowed_period"].is_null(), "{body}");
    let (status, body) = get(&router, &fixture, "path", old).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    // Starting before it: `allowed_period` is clipped by the row budget of
    // the retained days (S5-2), so the day markers are read first.
    let straddling = "environment=production&from=2026-11-01&to=2026-11-10";
    let (status, body) = get(&router, &fixture, "path", &with_goal(straddling, &goal)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");

    // A closed day with a goal is report_class raw: refused at admission
    // when every heavy raw slot is taken; without a goal it is not.
    let mut held = Vec::new();
    for _ in 0..crate::reports::queue::HEAVY_RAW_SERVICE {
        held.push(
            queue
                .admit(Uuid::new_v4(), true)
                .await
                .expect("heavy raw slot"),
        );
    }
    for dimension in ["path", "entry_path"] {
        let (status, body) = get(&router, &fixture, dimension, &with_goal(YESTERDAY, &goal)).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{dimension}: {body}");
        assert_eq!(body["code"], "rate_limited", "{body}");
    }
    let (status, body) = get(&router, &fixture, "path", YESTERDAY).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    drop(held);

    // Free slots, no ClickHouse: 503 with Retry-After.
    let path = breakdown_path(
        &fixture.home_org,
        &fixture.project,
        "path",
        &with_goal(YESTERDAY, &goal),
    );
    let (status, body, retry) = json_response(&router, Method::GET, &path, &fixture.viewer).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "temporarily_unavailable", "{body}");
    assert!(retry.is_some(), "503 carries Retry-After");
    set_clock(None);
}

fn row(body: &Value, value: Value) -> &Value {
    body["data"]["breakdown"]["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["value"] == value)
        .unwrap_or_else(|| panic!("row {value} in {body}"))
}

fn metric<'a>(row: &'a Value, key: &str) -> &'a Value {
    row["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .find(|m| m["key"] == key)
        .unwrap_or_else(|| panic!("{key} in {row}"))
}

fn fraction(metric: &Value) -> (Value, Value) {
    (metric["numerator"].clone(), metric["denominator"].clone())
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live ClickHouse"]
async fn breakdown_goal_against_live_clickhouse() {
    let (app, live) = app_with_optional_live_ch();
    assert!(
        live,
        "live CH required: METRILARK__CLICKHOUSE_QUERY__* must point at compose query_ro"
    );
    let fixture = seed(&app);
    // Today: golden 26's day (v1 /Done ×2 + signup ×2 on "/", v2 /done,
    // two server signups on "/"). Yesterday: v3 /Done, built into
    // aggregates — read raw all the same.
    write_golden_26_day(&fixture).await;
    let ids = fixture_ids(&fixture);
    let yesterday = Utc.with_ymd_and_hms(2026, 11, 10, 9, 0, 0).unwrap();
    write_raw(&[raw_event_at(ids, Some(3), "pageview", "/Done", yesterday)]).await;
    build_day(ids.1, ids.2, NaiveDate::from_ymd_opt(2026, 11, 10).unwrap()).await;
    let (router, _) = http::router(app);
    set_clock(Some(now()));
    let page = create_goal(
        &router,
        &fixture,
        json!({"name": "Done", "match": {"type": "pageview", "path": "/Done"}}),
    )
    .await;
    let server = create_goal(
        &router,
        &fixture,
        json!({"name": "Paid", "match": {"type": "event", "name": "signup", "source_class": "trusted_server"}}),
    )
    .await;

    // Event dimension, page goal: /Done anywhere in v1's day converts the
    // "/" row too; server signups rank "/" but are not its events.
    let (status, body) = get(&router, &fixture, "path", &with_goal(TODAY, &page)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done = row(&body, json!("/Done"));
    assert_eq!(metric(done, "goal_events")["value"], 2, "{body}");
    assert_eq!(
        fraction(metric(done, "conversion_rate")),
        (json!(1), json!(1))
    );
    let root = row(&body, json!("/"));
    assert_eq!(metric(root, "events")["value"], 2, "{body}");
    assert_eq!(metric(root, "goal_events")["value"], 0, "{body}");
    assert_eq!(
        fraction(metric(root, "conversion_rate")),
        (json!(1), json!(1))
    );
    assert_eq!(
        fraction(metric(row(&body, json!("/done")), "conversion_rate")),
        (json!(0), json!(1))
    );
    assert_eq!(body["data"]["breakdown"]["rows"][0]["value"], "/", "{body}");

    // Visit dimension, server goal: the server events lie outside visits —
    // their own (empty) entry path, zero counters, goal_events 2.
    let (status, body) = get(&router, &fixture, "entry_path", &with_goal(TODAY, &server)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let null = row(&body, Value::Null);
    assert_eq!(metric(null, "goal_events")["value"], 2, "{body}");
    assert_eq!(metric(null, "visits")["value"], 0, "{body}");
    for shown in body["data"]["breakdown"]["rows"].as_array().expect("rows") {
        assert_eq!(
            metric(shown, "conversion_rate")["reason"],
            "no_visitor_identity"
        );
    }

    // The built day is read raw as well; compared with it, today's /Done.
    let (status, body) = get(&router, &fixture, "path", &with_goal(YESTERDAY, &page)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        metric(row(&body, json!("/Done")), "goal_events")["value"],
        1
    );
    let compared = with_goal(&format!("{TODAY}&compare=previous_period"), &page);
    let (status, body) = get(&router, &fixture, "path", &compared).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["comparison"]["from"], "2026-11-10", "{body}");
    let done = row(&body, json!("/Done"));
    assert_eq!(metric(done, "goal_events")["previous"], 1, "{body}");
    assert_eq!(
        metric(done, "conversion_rate")["previous_numerator"],
        1,
        "{body}"
    );
    assert!(body.get("errors").is_none(), "{body}");

    // A filter narrows the population (3-10 S9): only its rows, echoed.
    let filtered = with_goal(
        &format!("{TODAY}&filter={}", urlencoding_lite("path:is:/Done")),
        &page,
    );
    let (status, body) = get(&router, &fixture, "path", &filtered).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data"]["filters"],
        json!([{"dimension": "path", "op": "is", "values": ["/Done"], "scope": "event"}]),
        "{body}"
    );
    let rows = body["data"]["breakdown"]["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 1, "{body}");
    assert_eq!(rows[0]["value"], "/Done", "{body}");

    // Raw gone before today: the comparison goes to errors[], the rows stay.
    seed_raw_floor(&fixture, "2026-11-11");
    let (status, body) = get(&router, &fixture, "path", &compared).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["errors"][0]["code"], "raw_not_retained", "{body}");
    assert_eq!(body["errors"][0]["block"], "comparison", "{body}");
    assert!(body["data"].get("comparison").is_none(), "{body}");
    let done = row(&body, json!("/Done"));
    assert_eq!(metric(done, "goal_events")["value"], 2, "{body}");
    assert!(
        metric(done, "goal_events").get("previous").is_none(),
        "{body}"
    );
    let (status, body) = get(&router, &fixture, "path", &with_goal(YESTERDAY, &page)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "raw_not_retained", "{body}");
    set_clock(None);
}
