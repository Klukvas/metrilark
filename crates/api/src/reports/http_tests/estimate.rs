//! 3-10 S5: `getRangeEstimate` (консилиум Q4).
//!
//! Without ClickHouse: the report's own 422/404 first, then 503 whatever
//! the floors say (the estimate reads `agg_day` markers), on a non-raw
//! permit. Live: the estimate of each report agrees with the report itself.

use super::overview_goal::create_goal;
use super::{
    Fixture, Floor, app, app_with_optional_live_ch, assert_field, create_funnel,
    funnel_report_path, json_response, overview_path, seed, seed_floor, urlencoding_lite,
};
use crate::http;
use axum::http::{Method, StatusCode};
use chrono::{DateTime, TimeZone, Utc};
use metrilark_query::set_clock;
use serde_json::{Value, json};
use uuid::Uuid;

const PERIOD: &str = "environment=production&from=2026-11-01&to=2026-11-10";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()
}

fn estimate_path(org: &str, project: &str, query: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/reports/range-estimate?{query}")
}

async fn estimate(router: &axum::Router, fixture: &Fixture, query: &str) -> (StatusCode, Value) {
    let path = estimate_path(&fixture.home_org, &fixture.project, query);
    let (status, body, _) = json_response(router, Method::GET, &path, &fixture.viewer).await;
    (status, body)
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn range_estimate_refusals_come_before_clickhouse() {
    let app = app();
    let fixture = seed(&app);
    let queue = app.report_queue.clone();
    let (router, _) = http::router(app);
    set_clock(Some(now()));

    let path = estimate_path(&fixture.foreign_org, &fixture.project, PERIOD);
    let (status, body, _) = json_response(&router, Method::GET, &path, &fixture.viewer).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "not_member", "{body}");

    let refusals = [
        (PERIOD.to_owned(), "query.report", "required"),
        (
            format!("{PERIOD}&report=sessions"),
            "query.report",
            "invalid_format",
        ),
        (
            format!("{PERIOD}&report=breakdown"),
            "query.dimension",
            "required",
        ),
        (
            format!("{PERIOD}&report=breakdown&dimension=nope"),
            "query.dimension",
            "invalid_format",
        ),
        (
            format!("{PERIOD}&report=funnel"),
            "query.funnel_id",
            "required",
        ),
        (
            format!("{PERIOD}&report=timeseries"),
            "query.metric",
            "required",
        ),
        (
            format!("{PERIOD}&report=timeseries&metric=goal_events"),
            "query.goal_id",
            "required",
        ),
        (
            format!("{PERIOD}&report=overview&goal_id=nope"),
            "query.goal_id",
            "invalid_format",
        ),
        (
            "environment=production&report=overview".to_owned(),
            "query.from",
            "required",
        ),
    ];
    for (query, path, code) in refusals {
        let (status, body) = estimate(&router, &fixture, &query).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {body}");
        assert_field(&body, path, code);
    }
    // An hourly series over 31 days: the series' own `invalid_query` (Q2).
    let long = "environment=production&from=2026-09-01&to=2026-11-10";
    let (status, body) = estimate(
        &router,
        &fixture,
        &format!("{long}&report=timeseries&metric=visitors&interval=hour"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_query", "{body}");

    // Unknown funnel and goal: 404, as the report.
    let missing_funnel = format!("fnl_{}", "0".repeat(26));
    let missing_goal = format!("goal_{}", "0".repeat(26));
    for query in [
        format!("{PERIOD}&report=funnel&funnel_id={missing_funnel}"),
        format!("{PERIOD}&report=overview&goal_id={missing_goal}"),
    ] {
        let (status, body) = estimate(&router, &fixture, &query).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{query}: {body}");
    }

    // Floors are known without ClickHouse, the markers are not: 503 even
    // for a period before agg_floor_date — and on a non-raw permit, so
    // a raw report's estimate is not refused at admission when every heavy
    // raw slot is taken.
    seed_floor(&fixture, Floor::Aggregates, "2026-11-05");
    let mut held = Vec::new();
    for _ in 0..crate::reports::queue::HEAVY_RAW_SERVICE {
        held.push(
            queue
                .admit(Uuid::new_v4(), true)
                .await
                .expect("heavy raw slot"),
        );
    }
    let funnel = create_funnel(&router, &fixture).await;
    for query in [
        format!("{PERIOD}&report=overview"),
        format!("{PERIOD}&report=funnel&funnel_id={funnel}"),
    ] {
        let path = estimate_path(&fixture.home_org, &fixture.project, &query);
        let (status, body, retry) =
            json_response(&router, Method::GET, &path, &fixture.viewer).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{query}: {body}");
        assert_eq!(body["code"], "temporarily_unavailable", "{body}");
        assert!(retry.is_some(), "503 carries Retry-After");
    }
    drop(held);
    set_clock(None);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live ClickHouse"]
async fn range_estimate_against_live_clickhouse() {
    let (app, live) = app_with_optional_live_ch();
    assert!(
        live,
        "live CH required: METRILARK__CLICKHOUSE_QUERY__* must point at compose query_ro"
    );
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    set_clock(Some(now()));
    let goal = create_goal(
        &router,
        &fixture,
        json!({"name": "Signup", "match": {"type": "event", "name": "signup"}}),
    )
    .await;
    let funnel = create_funnel(&router, &fixture).await;
    let filter = urlencoding_lite("prop:plan:is:pro");
    let foreign = "timezone=Europe/Kyiv";

    let cases = [
        (
            format!("{PERIOD}&report=overview"),
            "overview",
            "aggregates",
        ),
        (format!("{PERIOD}&report=goals"), "goals", "aggregates"),
        (
            format!("{PERIOD}&report=breakdown&dimension=path&filter={filter}"),
            "breakdown",
            "raw",
        ),
        (
            format!("{PERIOD}&report=breakdown&dimension=browser&{foreign}"),
            "breakdown",
            "raw",
        ),
        (
            format!(
                "{PERIOD}&report=breakdown&dimension=path&goal_id={goal}&compare=previous_period"
            ),
            "breakdown",
            "raw",
        ),
        (
            format!("{PERIOD}&report=overview&goal_id={goal}&{foreign}"),
            "overview",
            "raw",
        ),
        (
            format!("{PERIOD}&report=timeseries&metric=pageviews&interval=hour"),
            "timeseries",
            "aggregates",
        ),
        (
            format!(
                "{PERIOD}&report=timeseries&metric=visitors&interval=hour&compare=previous_period"
            ),
            "timeseries",
            "raw",
        ),
        (
            format!("{PERIOD}&report=funnel&funnel_id={funnel}"),
            "funnel",
            "raw",
        ),
    ];
    for (query, report, route_kind) in &cases {
        let (status, body) = estimate(&router, &fixture, query).await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        assert_eq!(
            body,
            json!({"report": report, "route": route_kind, "allowed": true}),
            "{query}"
        );
    }

    // Raw gone before 2026-11-05: raw routes say raw_not_retained from the
    // floor (no rows here, so the budget clips nothing), aggregates routes
    // stay allowed — and the report itself answers the same code.
    // A Kyiv report day starts inside the project's analytic day before it,
    // so in Kyiv the floor is the next report date (review S10b).
    seed_floor(&fixture, Floor::Raw, "2026-11-05");
    let raw_floor = json!({"from": "2026-11-05", "to": "2026-11-10", "max_days": 6});
    let kyiv_floor = json!({"from": "2026-11-06", "to": "2026-11-10", "max_days": 5});
    for (query, report, route_kind) in &cases {
        let (status, body) = estimate(&router, &fixture, query).await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        let allowed_period = if query.contains(foreign) {
            &kyiv_floor
        } else {
            &raw_floor
        };
        let expected = if *route_kind == "raw" {
            json!({"report": report, "route": route_kind, "allowed": false,
                   "limit_reason": "raw_not_retained", "allowed_period": allowed_period})
        } else {
            json!({"report": report, "route": route_kind, "allowed": true})
        };
        assert_eq!(body, expected, "{query}");
    }
    let report = funnel_report_path(&fixture.home_org, &fixture.project, &funnel, PERIOD);
    let (status, body, _) = json_response(&router, Method::GET, &report, &fixture.viewer).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "raw_not_retained", "{body}");
    assert_eq!(body["details"]["allowed_period"], raw_floor, "{body}");

    // Aggregates gone before 2026-11-03: history_not_retained comes first on
    // every route, with allowed_period from agg_floor_date; the overview
    // answers the same.
    seed_floor(&fixture, Floor::Aggregates, "2026-11-03");
    let history = json!({"from": "2026-11-03", "to": "2026-11-10", "max_days": 8});
    for (query, report, route_kind) in &cases {
        let (status, body) = estimate(&router, &fixture, query).await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        assert_eq!(
            body,
            json!({"report": report, "route": route_kind, "allowed": false,
                   "limit_reason": "history_not_retained", "allowed_period": history}),
            "{query}"
        );
    }
    let report = overview_path(&fixture.home_org, &fixture.project, PERIOD);
    let (status, body, _) = json_response(&router, Method::GET, &report, &fixture.viewer).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "history_not_retained", "{body}");
    assert_eq!(body["details"]["allowed_period"], history, "{body}");
    set_clock(None);
}
