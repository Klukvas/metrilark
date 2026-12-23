//! 3-10 S9 review: the raw budget of an overview filtered over aggregates.
//!
//! `prop:plan:is:pro` reads aggregates, but 10.11 has events and no
//! `prop:plan` row in `agg_dim_daily`, so a side with 10.11 reads raw
//! whole (S9-10); 11.11 has the key and stays on aggregates. Each built day
//! holds 3 events. With the budget pinned at 2 rows: the current side over
//! it is 422 `range_too_large`; a current side within it whose previous
//! side would cross it answers 200 with `errors[comparison]`
//! `range_too_large` and no previous values. Without the pin both read.
//!
//! 3-07 S8 (D1): `getRangeEstimate` of the same overviews plans the side
//! as the overview does, so it answers the overview's own decision: the
//! side over 10.11 is `route = raw`, refused by the budget pin or by a raw
//! floor after it, while 11.11 stays on aggregates and allowed.
use super::foreign_tz_goal::build_day;
use super::overview_goal::{fixture_ids, raw_event_at, write_raw};
use super::{
    Fixture, Floor, app_with_optional_live_ch, json_response, overview_path, seed, seed_floor,
};
use crate::http;
use axum::http::{Method, StatusCode};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use metrilark_query::{set_clock, set_raw_budget_rows};
use serde_json::{Value, json};

const FILTER: &str = "filter=prop%3Aplan%3Ais%3Apro";

fn at(day: u32, hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, day, hour, 0, 0).unwrap()
}

fn events(body: &Value) -> &Value {
    body["data"]["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .find(|metric| metric["key"] == "events")
        .expect("events")
}

/// 10.11 without `prop:plan`, 11.11 with it, both days built.
async fn plan_days() -> (axum::Router, Fixture) {
    let (app, live) = app_with_optional_live_ch();
    assert!(
        live,
        "live CH required: METRILARK__CLICKHOUSE_QUERY__* must point at compose query_ro"
    );
    let fixture = seed(&app);
    let ids = fixture_ids(&fixture);
    let (_, project, environment) = ids;
    let event = |visitor: u64, day: u32, plan: Option<&str>| {
        let mut row = raw_event_at(ids, Some(visitor), "click", "/a", at(day, visitor as u32));
        row.properties = plan
            .map(|plan| [("plan".to_owned(), plan.to_owned())].into())
            .unwrap_or_default();
        row
    };
    write_raw(&[
        event(1, 10, None),
        event(2, 10, None),
        event(3, 10, None),
        event(4, 11, Some("pro")),
        event(5, 11, Some("pro")),
        event(6, 11, Some("free")),
    ])
    .await;
    for day in [10, 11] {
        build_day(
            project,
            environment,
            NaiveDate::from_ymd_opt(2026, 11, day).expect("a November date"),
        )
        .await;
    }
    let (router, _) = http::router(app);
    (router, fixture)
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live ClickHouse"]
async fn the_raw_budget_covers_both_sides_of_an_aggregate_filter() {
    let (router, fixture) = plan_days().await;
    set_clock(Some(at(12, 10)));
    let overview = |query: &str| {
        overview_path(
            &fixture.home_org,
            &fixture.project,
            &format!("environment=production&{query}&{FILTER}"),
        )
    };
    let raw_side = overview("from=2026-11-10&to=2026-11-10");
    let compared = overview("from=2026-11-11&to=2026-11-11&compare=previous_period");

    set_raw_budget_rows(Some(2));
    let (status, body, _) = json_response(&router, Method::GET, &raw_side, &fixture.viewer).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "range_too_large", "{body}");

    let (status, body, _) = json_response(&router, Method::GET, &compared, &fixture.viewer).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["errors"][0]["code"], "range_too_large", "{body}");
    assert_eq!(body["errors"][0]["block"], "comparison", "{body}");
    assert!(body["data"].get("comparison").is_none(), "{body}");
    assert_eq!(events(&body)["value"], 2, "{body}");
    assert!(events(&body).get("previous").is_none(), "{body}");

    set_raw_budget_rows(None);
    let (status, body, _) = json_response(&router, Method::GET, &raw_side, &fixture.viewer).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(events(&body)["value"], 0, "{body}");
    let (status, body, _) = json_response(&router, Method::GET, &compared, &fixture.viewer).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.get("errors").is_none_or(Value::is_null), "{body}");
    assert_eq!(events(&body)["value"], 2, "{body}");
    assert_eq!(events(&body)["previous"], 0, "{body}");
    set_clock(None);
}

/// The estimate of a filtered overview, checked against the overview at
/// the same moment: 200 is `allowed`, a 422 is its `limit_reason` and
/// `allowed_period`.
async fn estimate_agrees(router: &axum::Router, fixture: &Fixture, period: &str) -> Value {
    let query = format!("environment=production&{period}&{FILTER}");
    let report = overview_path(&fixture.home_org, &fixture.project, &query);
    let (status, report, _) = json_response(router, Method::GET, &report, &fixture.viewer).await;
    let estimate = format!(
        "/api/v1/orgs/{}/projects/{}/reports/range-estimate?{query}&report=overview",
        fixture.home_org, fixture.project
    );
    let (estimate_status, estimate, _) =
        json_response(router, Method::GET, &estimate, &fixture.viewer).await;
    assert_eq!(estimate_status, StatusCode::OK, "{period}: {estimate}");
    assert_eq!(
        estimate["allowed"],
        status == StatusCode::OK,
        "{period}: {report} / {estimate}"
    );
    if status != StatusCode::OK {
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{period}: {report}"
        );
        assert_eq!(
            estimate["limit_reason"], report["code"],
            "{period}: {report} / {estimate}"
        );
        assert_eq!(
            estimate.get("allowed_period"),
            report["details"].get("allowed_period"),
            "{period}: {report} / {estimate}"
        );
    }
    estimate
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live ClickHouse"]
async fn the_estimate_of_a_filtered_overview_plans_its_side() {
    let (router, fixture) = plan_days().await;
    set_clock(Some(at(12, 10)));
    let raw_side = "from=2026-11-10&to=2026-11-10";
    let aggregate_side = "from=2026-11-11&to=2026-11-11";
    let compared = "from=2026-11-11&to=2026-11-11&compare=previous_period";
    let allowed =
        |route_kind: &str| json!({"report": "overview", "route": route_kind, "allowed": true});

    let estimate = estimate_agrees(&router, &fixture, raw_side).await;
    assert_eq!(estimate, allowed("raw"));
    let estimate = estimate_agrees(&router, &fixture, aggregate_side).await;
    assert_eq!(estimate, allowed("aggregates"));

    // The budget refuses the raw side; a refused previous side is the
    // report's `errors[comparison]`, not its 422.
    set_raw_budget_rows(Some(2));
    let estimate = estimate_agrees(&router, &fixture, raw_side).await;
    assert_eq!(estimate["route"], "raw", "{estimate}");
    assert_eq!(estimate["limit_reason"], "range_too_large", "{estimate}");
    let estimate = estimate_agrees(&router, &fixture, compared).await;
    assert_eq!(estimate, allowed("aggregates"));
    set_raw_budget_rows(None);

    // Raw gone before 11.11: the side over 10.11 reads raw whole, so it is
    // `raw_not_retained` though its form reads aggregates (golden 51#0/#3).
    seed_floor(&fixture, Floor::Raw, "2026-11-11");
    let estimate = estimate_agrees(&router, &fixture, raw_side).await;
    assert_eq!(
        estimate,
        json!({"report": "overview", "route": "raw", "allowed": false,
               "limit_reason": "raw_not_retained"})
    );
    let estimate = estimate_agrees(&router, &fixture, aggregate_side).await;
    assert_eq!(estimate, allowed("aggregates"));
    set_clock(None);
}
