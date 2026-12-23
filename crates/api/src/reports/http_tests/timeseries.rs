//! 3-10 S1: `getTimeseriesReport` over HTTP (OpenAPI `TimeseriesQuery`,
//! metrics.md «Временные ряды»).
//!
//! Refusals need no ClickHouse: another organization is 403 `not_member`,
//! a missing or unknown `metric` / `interval`, a goal metric without
//! `goal_id` and an hourly series over 31 days are 422, an unknown goal is
//! 404, aggregates gone and hidden filter keys are 422 even where the slice
//! is not built yet. A valid series without ClickHouse is 503, a filtered
//! one too. A compared «today», hourly visitors
//! and an hourly goal are admitted as `report_class` raw.
//!
//! The live case builds two past days into aggregates and keeps today in
//! raw, then reads: today, the aggregate days, goal series (aggregate days,
//! today raw, hours, Kyiv report dates), today's hourly visitors, a built
//! day in hours, a week compared up to
//! `until`, a closed comparison, a foreign timezone, a filtered series,
//! the comparison's `errors[]` for raw gone and for a paired day
//! before the timezone floor (the review's UTC → New York month), hours
//! before that floor by analytic date, and points in a data gap.
use super::foreign_tz_goal::build_day;
use super::overview_goal::{create_goal, fixture_ids, raw_event_at, write_raw};
use super::{
    Fixture, app, app_with_optional_live_ch, assert_field, assert_filter_not_allowed,
    exclude_via_registry_job, json_response, psql_scalar, seed, seed_full_period_gap,
    seed_raw_floor, seed_registry, urlencoding_lite,
};
use crate::{dto, http};
use axum::http::{Method, StatusCode};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use metrilark_query::set_clock;
use serde_json::{Value, json};
use uuid::Uuid;

const TODAY: &str = "environment=production&from=2026-11-11&to=2026-11-11";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()
}

fn series_path(org: &str, project: &str, query: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/reports/timeseries?{query}")
}

async fn get(router: &axum::Router, fixture: &Fixture, query: &str) -> (StatusCode, Value) {
    let path = series_path(&fixture.home_org, &fixture.project, query);
    let (status, body, _) = json_response(router, Method::GET, &path, &fixture.viewer).await;
    (status, body)
}

fn values(body: &Value) -> Vec<Value> {
    body["data"]["timeseries"]["points"]
        .as_array()
        .expect("points")
        .iter()
        .map(|point| point["value"].clone())
        .collect()
}

fn set_agg_floor(fixture: &Fixture, floor: &str) {
    let project = dto::parse_id("prj", &fixture.project).expect("project");
    psql_scalar(
        &format!(
            "UPDATE public.project SET agg_floor_date='{floor}' WHERE id='{project}' RETURNING id"
        ),
        "postgres",
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn timeseries_refusals_come_before_clickhouse() {
    let app = app();
    let fixture = seed(&app);
    seed_registry(&fixture);
    exclude_via_registry_job(&fixture, "session_hash").await;
    let queue = app.report_queue.clone();
    let (router, _) = http::router(app);
    set_clock(Some(now()));

    let foreign = series_path(
        &fixture.foreign_org,
        &fixture.project,
        &format!("{TODAY}&metric=visitors"),
    );
    let (status, body, _) = json_response(&router, Method::GET, &foreign, &fixture.viewer).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "not_member", "{body}");

    for (query, path, code) in [
        (TODAY.to_owned(), "query.metric", "required"),
        (
            format!("{TODAY}&metric=sessions"),
            "query.metric",
            "invalid_format",
        ),
        (
            format!("{TODAY}&metric=visitors&interval=minute"),
            "query.interval",
            "invalid_format",
        ),
        (
            format!("{TODAY}&metric=conversion_rate"),
            "query.goal_id",
            "required",
        ),
        (
            format!("{TODAY}&metric=visitors&goal_id=signup"),
            "query.goal_id",
            "invalid_format",
        ),
    ] {
        let (status, body) = get(&router, &fixture, &query).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {body}");
        assert_field(&body, path, code);
    }

    // Hourly series are capped at 31 days (metrics.md «Временные ряды»).
    let (status, body) = get(
        &router,
        &fixture,
        "environment=production&from=2026-10-01&to=2026-11-11&metric=visitors&interval=hour",
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_query", "{body}");
    assert_eq!(
        body["details"]["fields"],
        json!([{"path": "query.interval", "code": "not_allowed"}]),
        "{body}"
    );

    let missing = dto::typeid(
        "goal",
        Uuid::from_u128(0x0190_f5c2_0000_7000_8000_0000_dead_beef),
    );
    let (status, body) = get(
        &router,
        &fixture,
        &format!("{TODAY}&metric=goal_events&goal_id={missing}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found", "{body}");

    // Valid requests reach ClickHouse (absent here → 503, closed body).
    let own = create_goal(
        &router,
        &fixture,
        json!({"name": "Signup", "match": {"type": "event", "name": "signup"}}),
    )
    .await;
    for query in [
        format!("{TODAY}&metric=visitors"),
        format!("{TODAY}&metric=pageviews&interval=week&compare=previous_period"),
        format!("{TODAY}&metric=visitors&interval=hour"),
        format!("{TODAY}&metric=goal_events&goal_id={own}"),
        format!(
            "{TODAY}&metric=pageviews&filter={}",
            urlencoding_lite("browser:is:Chrome")
        ),
    ] {
        let (status, body) = get(&router, &fixture, &query).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{query}: {body}");
        assert_eq!(body["code"], "temporarily_unavailable", "{query}: {body}");
        assert!(body.get("details").is_none(), "{query}: {body}");
    }

    // The 503 without ClickHouse comes after every request check: a hidden
    // filter key and aggregates gone answer 422 for an hourly series too.
    let hidden_filter = format!(
        "{TODAY}&metric=visitors&interval=hour&filter={}",
        urlencoding_lite("prop:session_hash:is:abc")
    );
    let (status, body) = get(&router, &fixture, &hidden_filter).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_filter_not_allowed(&body, "query.filter[0]");
    set_agg_floor(&fixture, "2026-11-01");
    let (status, body) = get(
        &router,
        &fixture,
        &format!(
            "environment=production&from=2026-10-20&to=2026-10-25&metric=goal_events\
             &interval=hour&goal_id={own}"
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "history_not_retained", "{body}");

    // A compared «today» reads its paired day raw: with every heavy raw
    // slot taken it is refused at admission, a compared closed day is not.
    let mut held = Vec::new();
    for _ in 0..crate::reports::queue::HEAVY_RAW_SERVICE {
        held.push(
            queue
                .admit(Uuid::new_v4(), true)
                .await
                .expect("heavy raw slot"),
        );
    }
    let (status, body) = get(
        &router,
        &fixture,
        &format!("{TODAY}&metric=pageviews&compare=previous_period"),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["code"], "rate_limited", "{body}");
    // Hourly visitors, an hourly goal and an hourly series with a filter
    // are read from raw only (консилиум 3-10 Q1); hourly pageviews are not.
    for query in [
        format!("{TODAY}&metric=visitors&interval=hour"),
        format!("{TODAY}&metric=conversion_rate&interval=hour&goal_id={own}"),
        format!(
            "{TODAY}&metric=pageviews&interval=hour&filter={}",
            urlencoding_lite("browser:is:Chrome")
        ),
    ] {
        let (status, body) = get(&router, &fixture, &query).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{query}: {body}");
    }
    let (status, body) = get(
        &router,
        &fixture,
        "environment=production&from=2026-11-10&to=2026-11-10&metric=pageviews&interval=hour",
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let (status, body) = get(
        &router,
        &fixture,
        "environment=production&from=2026-11-10&to=2026-11-10&metric=pageviews\
         &compare=previous_period",
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    drop(held);
    set_clock(None);
}

/// Two built days (10.11, 11.11) and today (12.11) in raw, project in UTC.
pub(super) async fn write_three_days(fixture: &Fixture) {
    let ids = fixture_ids(fixture);
    let event = |visitor, path, day, hour, minute| {
        let at = Utc
            .with_ymd_and_hms(2026, 11, day, hour, minute, 0)
            .unwrap();
        raw_event_at(ids, Some(visitor), "pageview", path, at)
    };
    write_raw(&[
        event(1, "/", 10, 9, 0),
        event(2, "/", 10, 9, 5),
        event(1, "/", 11, 8, 0),
        event(3, "/", 11, 22, 30),
        event(1, "/", 12, 9, 0),
        event(2, "/", 12, 9, 1),
        event(1, "/a", 12, 9, 2),
    ])
    .await;
    let (_, project, environment) = ids;
    for day in [10, 11] {
        build_day(
            project,
            environment,
            NaiveDate::from_ymd_opt(2026, 11, day).expect("day"),
        )
        .await;
    }
}

const LIVE_TODAY: &str = "environment=production&from=2026-11-12&to=2026-11-12";
const BUILT_DAYS: &str = "environment=production&from=2026-11-10&to=2026-11-11";

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live ClickHouse"]
async fn timeseries_against_live_clickhouse() {
    let (app, live) = app_with_optional_live_ch();
    assert!(
        live,
        "live CH required: METRILARK__CLICKHOUSE_QUERY__* must point at compose query_ro"
    );
    let fixture = seed(&app);
    write_three_days(&fixture).await;
    let (router, _) = http::router(app);
    set_clock(Some(Utc.with_ymd_and_hms(2026, 11, 12, 10, 0, 0).unwrap()));

    // Today from raw up to now: one incomplete point, two visitors.
    let (status, body) = get(&router, &fixture, &format!("{LIVE_TODAY}&metric=visitors")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let series = &body["data"]["timeseries"];
    assert_eq!(series["metric"], "visitors", "{body}");
    assert_eq!(series["interval"], "day", "{body}");
    assert_eq!(series["unit"], "visitor_days", "{body}");
    assert_eq!(series["basis"], "daily_unique_sum", "{body}");
    assert_eq!(
        series["points"][0]["start"], "2026-11-12T00:00:00Z",
        "{body}"
    );
    assert_eq!(series["points"][0]["incomplete"], true, "{body}");
    assert_eq!(values(&body), [json!(2)], "{body}");

    // Built days from agg_day.
    for (metric, expected) in [("pageviews", [2, 2]), ("visitors", [2, 2])] {
        let (status, body) = get(&router, &fixture, &format!("{BUILT_DAYS}&metric={metric}")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            values(&body),
            expected.map(|v| json!(v)),
            "{metric}: {body}"
        );
    }

    // A week from Monday against the previous week up to the same instant.
    let (status, body) = get(
        &router,
        &fixture,
        "environment=production&from=2026-11-09&to=2026-11-12&metric=pageviews\
         &interval=week&compare=previous_period",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["comparison"]["from"], "2026-11-05", "{body}");
    assert_eq!(
        body["data"]["comparison"]["until"], "2026-11-08T10:00:00Z",
        "{body}"
    );
    assert_eq!(values(&body), [json!(7)], "{body}");
    assert_eq!(
        body["data"]["timeseries"]["points"][0]["previous"], 0,
        "{body}"
    );

    // A closed day against a closed day, both from aggregates.
    let (status, body) = get(
        &router,
        &fixture,
        "environment=production&from=2026-11-11&to=2026-11-11&metric=pageviews\
         &compare=previous_period",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data"]["comparison"],
        json!({"from": "2026-11-10", "to": "2026-11-10"})
    );
    assert_eq!(
        body["data"]["timeseries"]["points"][0]["previous"], 2,
        "{body}"
    );

    // Goal series. «/» over the built days from agg_dim_daily, «/a» today
    // from raw (visitor 1 of 2), by the hour, and «/» by Kyiv dates.
    let home = create_goal(
        &router,
        &fixture,
        json!({"name": "Home", "match": {"type": "pageview", "path": "/"}}),
    )
    .await;
    let page_a = create_goal(
        &router,
        &fixture,
        json!({"name": "A", "match": {"type": "pageview", "path": "/a"}}),
    )
    .await;
    let (status, body) = get(
        &router,
        &fixture,
        &format!("{BUILT_DAYS}&metric=goal_events&goal_id={home}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(values(&body), [json!(2), json!(2)], "{body}");
    let (status, body) = get(
        &router,
        &fixture,
        &format!("{LIVE_TODAY}&metric=conversion_rate&goal_id={page_a}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let point = &body["data"]["timeseries"]["points"][0];
    assert_eq!(
        (&point["value"], &point["numerator"], &point["denominator"]),
        (&json!(0.5), &json!(1), &json!(2)),
        "{body}"
    );
    let (status, body) = get(
        &router,
        &fixture,
        &format!("{LIVE_TODAY}&metric=conversion_rate&interval=hour&goal_id={page_a}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data"]["timeseries"]["basis"], "hourly_unique",
        "{body}"
    );
    let hour = &body["data"]["timeseries"]["points"][9];
    assert_eq!(
        (&hour["value"], &hour["numerator"], &hour["denominator"]),
        (&json!(0.5), &json!(1), &json!(2)),
        "{body}"
    );
    let kyiv_goal = format!(
        "environment=production&from=2026-11-11&to=2026-11-12&timezone=Europe/Kyiv\
         &metric=goal_events&goal_id={home}"
    );
    let (status, body) = get(&router, &fixture, &kyiv_goal).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(values(&body), [json!(1), json!(3)], "{body}");

    // Kyiv days over agg_15m and today's raw buckets: 11.11 has 08:00Z,
    // 12.11 begins at 11.11 22:00Z; visitors are null there.
    let kyiv = "environment=production&from=2026-11-11&to=2026-11-12&timezone=Europe/Kyiv";
    let (status, body) = get(&router, &fixture, &format!("{kyiv}&metric=pageviews")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(values(&body), [json!(1), json!(4)], "{body}");
    assert_eq!(
        body["data"]["timeseries"]["points"][1]["start"],
        "2026-11-11T22:00:00Z"
    );
    let (status, body) = get(&router, &fixture, &format!("{kyiv}&metric=visitors")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let point = &body["data"]["timeseries"]["points"][0];
    assert!(point["value"].is_null(), "{body}");
    assert_eq!(point["reason"], "timezone_differs_from_project", "{body}");

    // Hours of today: visitors unique within the hour, from raw.
    let (status, body) = get(
        &router,
        &fixture,
        &format!("{LIVE_TODAY}&metric=visitors&interval=hour"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let series = &body["data"]["timeseries"];
    assert_eq!(series["unit"], "visitors", "{body}");
    assert_eq!(series["basis"], "hourly_unique", "{body}");
    let hours = values(&body);
    assert_eq!(hours.len(), 11, "00:00 … the hour with now: {body}");
    assert_eq!(hours[9], json!(2), "{body}");
    assert_eq!(hours[8], json!(0), "{body}");
    assert_eq!(series["points"][10]["incomplete"], true, "{body}");
    // Hours of a built day from agg_15m: 08:00 and 22:30.
    let (status, body) = get(
        &router,
        &fixture,
        "environment=production&from=2026-11-11&to=2026-11-11&metric=pageviews&interval=hour",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let hours = values(&body);
    assert_eq!(hours.len(), 24, "{body}");
    assert_eq!(
        (hours[8].clone(), hours[22].clone()),
        (json!(1), json!(1)),
        "{body}"
    );
    assert_eq!(
        hours.iter().filter(|v| **v == json!(0)).count(),
        22,
        "{body}"
    );

    // A filtered series reads its days raw and echoes the groups (S9).
    let filtered = format!(
        "{BUILT_DAYS}&metric=pageviews&filter={}",
        urlencoding_lite("browser:is:Chrome")
    );
    let (status, body) = get(&router, &fixture, &filtered).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data"]["filters"],
        json!([{"dimension": "browser", "op": "is", "values": ["Chrome"], "scope": "visit"}]),
        "{body}"
    );

    // Raw gone before 11.11: the paired today (10.11 up to 10:00) cannot be
    // read, so the comparison goes to errors[] and the series stays.
    seed_raw_floor(&fixture, "2026-11-11");
    let compared_today = "environment=production&from=2026-11-11&to=2026-11-12&metric=pageviews\
                          &compare=previous_period";
    let (status, body) = get(&router, &fixture, compared_today).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["errors"][0]["code"], "raw_not_retained", "{body}");
    assert_eq!(body["errors"][0]["block"], "comparison", "{body}");
    assert!(body["data"].get("comparison").is_none(), "{body}");
    assert_eq!(values(&body), [json!(2), json!(3)], "{body}");
    assert!(
        body["data"]["timeseries"]["points"][0]
            .get("previous")
            .is_none()
    );
    // Hourly visitors read raw: a period before the raw floor is refused
    // before any read.
    let (status, body) = get(
        &router,
        &fixture,
        "environment=production&from=2026-11-10&to=2026-11-10&metric=visitors&interval=hour",
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "raw_not_retained", "{body}");
    // So is an hourly series with one dimension filter (review S2 m1).
    let filtered_hours = format!(
        "environment=production&from=2026-11-10&to=2026-11-10&metric=pageviews&interval=hour\
         &filter={}",
        urlencoding_lite("browser:is:Chrome")
    );
    let (status, body) = get(&router, &fixture, &filtered_hours).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "raw_not_retained", "{body}");
    // A foreign-timezone conversion is null at every point: nothing is
    // read raw, so raw gone is no refusal (review S2 m2).
    for interval in ["hour", "day"] {
        let (status, body) = get(
            &router,
            &fixture,
            &format!(
                "environment=production&from=2026-11-10&to=2026-11-10&timezone=Europe/Kyiv\
                 &metric=conversion_rate&interval={interval}&goal_id={page_a}"
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{interval}: {body}");
        let point = &body["data"]["timeseries"]["points"][0];
        assert_eq!(point["reason"], "timezone_differs_from_project", "{body}");
    }

    // The review's case: switched UTC → New York at 12.11 00:00Z and
    // materialized, so only New York and the floor are kept. A month is
    // built by analytic dates; the paired today (31.10) is before the
    // floor, so its cut is unknown and the comparison goes to errors[].
    let project = dto::parse_id("prj", &fixture.project).expect("project");
    psql_scalar(
        &format!(
            "UPDATE public.project SET timezone='America/New_York', \
             timezone_floor_date='2026-11-12', timezone_floor_day_start='2026-11-12T00:00:00Z' \
             WHERE id='{project}' RETURNING id"
        ),
        "postgres",
    );
    let (status, body) = get(
        &router,
        &fixture,
        "environment=production&from=2026-11-01&to=2026-11-12&metric=pageviews\
         &compare=previous_period",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["period"]["timezone"], "America/New_York", "{body}");
    let points = body["data"]["timeseries"]["points"]
        .as_array()
        .expect("points");
    assert_eq!(points.len(), 12, "{body}");
    assert_eq!(points[9]["value"], 2, "10.11 by its analytic date: {body}");
    assert_eq!(points[10]["end"], "2026-11-12T00:00:00Z", "{body}");
    assert_eq!(points[11]["value"], 3, "{body}");
    assert_eq!(body["errors"][0]["code"], "history_not_retained", "{body}");
    assert_eq!(body["errors"][0]["block"], "comparison", "{body}");

    // Hours before the floor (review S2 M1): the days before it keep the
    // old zone's offset at the floor (UTC, S10b), so a visit of analytic
    // 11.11 at 02:00Z is in 11.11's third hour; 11.11's hours sum to the
    // day KPI, and 10.11 keeps its own two visits.
    let (_, project_id, environment) = fixture_ids(&fixture);
    write_raw(&[raw_event_at(
        fixture_ids(&fixture),
        Some(4),
        "pageview",
        "/b",
        Utc.with_ymd_and_hms(2026, 11, 11, 2, 0, 0).unwrap(),
    )])
    .await;
    build_day(
        project_id,
        environment,
        NaiveDate::from_ymd_opt(2026, 11, 11).unwrap(),
    )
    .await;
    let two_days = "environment=production&from=2026-11-10&to=2026-11-11&metric=visits";
    let (status, body) = get(&router, &fixture, two_days).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(values(&body), [json!(2), json!(3)], "day KPI: {body}");
    let (status, body) = get(&router, &fixture, &format!("{two_days}&interval=hour")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let hours: Vec<u64> = values(&body)
        .iter()
        .map(|v| v.as_u64().unwrap_or(0))
        .collect();
    assert_eq!(hours.len(), 24 + 24, "{body}");
    assert_eq!(
        hours[..24].iter().sum::<u64>(),
        2,
        "10.11 not polluted: {body}"
    );
    assert_eq!(
        hours[24..].iter().sum::<u64>(),
        3,
        "11.11 = its KPI: {body}"
    );
    assert_eq!(hours[26], 1, "02:00Z in 11.11's third hour: {body}");

    // A gap over the whole period: every point is unavailable.
    seed_full_period_gap(&fixture);
    let (status, body) = get(&router, &fixture, &format!("{BUILT_DAYS}&metric=pageviews")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for point in body["data"]["timeseries"]["points"]
        .as_array()
        .expect("points")
    {
        assert!(point["value"].is_null(), "{body}");
        assert_eq!(point["reason"], "data_unavailable", "{body}");
        assert!(point.get("numerator").is_none(), "{body}");
    }
    assert!(
        !body["data_gaps"].as_array().expect("data_gaps").is_empty(),
        "{body}"
    );
    set_clock(None);
}
