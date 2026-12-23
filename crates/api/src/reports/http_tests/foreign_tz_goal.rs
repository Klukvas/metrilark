//! 3-05 S6 review: goals in a report timezone other than the project's.
//!
//! The project is in `Etc/UTC`, the report in `Europe/Kyiv` (UTC+2 in
//! November), `now` = 12.11 10:00Z, so «today» is Kyiv 12.11 and its
//! previous period is Kyiv 11.11 cut at 11.11 10:00Z. The two past analytic
//! days are built into aggregates by the builder, as in production:
//!
//! * e1, e2 — /Done at 10.11 23:00Z and 23:30Z (analytic 10.11, Kyiv 11.11);
//! * e3 — /Done at 11.11 08:00Z (analytic 11.11, Kyiv 11.11);
//! * e4 — /Done at 11.11 21:30Z (analytic 11.11, Kyiv 11.11 23:30, after
//!   the previous period's cut);
//! * e5 — /Done at 11.11 22:30Z (analytic 11.11, Kyiv 12.11 00:30).
//!
//! Goal events go by the report's date of `accepted_at` (metrics.md
//! «Периоды и timezone»): Kyiv 12.11 has e5 (1), the cut Kyiv 11.11 has
//! e1–e3 (3); by analytic day they would be 0 and 1. The KPI with `goal_id`
//! equals the KPI without it, previous side included. The breakdown with
//! `goal_id` reads the same report dates: its rows' `goal_events` add up to
//! the overview's (3-10 S4 review M2); so does the breakdown without it
//! (S10c), and its comparison is refused once the analytic day before the
//! previous Kyiv day is gone.
use super::overview_goal::{create_goal, fixture_ids, goal_metric, raw_event_at, write_raw};
use super::{
    app_with_optional_live_ch, breakdown_path, goals_path, json_response, overview_path, seed,
    seed_raw_floor,
};
use crate::http;
use axum::http::{Method, StatusCode};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use metrilark_processing::registry::RegistrySnapshot;
use metrilark_processing::{BuildDayRequest, SourceCursor, replace_day};
use metrilark_query::set_clock;
use serde_json::{Value, json};
use uuid::Uuid;

const KYIV_TODAY_COMPARED: &str = "environment=production&from=2026-11-12&to=2026-11-12\
     &timezone=Europe/Kyiv&compare=previous_period";

fn at(day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, day, hour, minute, 0)
        .unwrap()
}

/// Builds the analytic day's aggregates of this project, as the worker's
/// builder does after the day closes.
pub(super) async fn build_day(project: Uuid, environment: Uuid, day: NaiveDate) {
    let settings = metrilark_core::config::Settings::load().expect("settings");
    let builder = metrilark_storage::clickhouse::client(&settings.clickhouse_builder)
        .expect("ClickHouse builder client from METRILARK__CLICKHOUSE_BUILDER__*");
    replace_day(
        &builder,
        &BuildDayRequest {
            day,
            rebuild: vec![(project, environment)],
            source: SourceCursor {
                epoch: 1,
                txid: 1,
                seq: 1,
            },
            registry: RegistrySnapshot::default(),
            invalidate_marker_first: false,
        },
    )
    .await
    .expect("builder must build the day against the CI ClickHouse");
}

/// The dictionary metrics: everything before the goal's two.
fn kpi(body: &Value) -> Vec<Value> {
    body["data"]["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .filter(|m| m["key"] != "conversion_rate" && m["key"] != "goal_events")
        .cloned()
        .collect()
}

/// A breakdown row's metric by key.
fn row_metric(row: &Value, key: &str) -> Value {
    row["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .find(|m| m["key"] == key)
        .cloned()
        .expect("metric")
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live ClickHouse"]
async fn foreign_timezone_goal_events_follow_report_dates_and_keep_the_kpi() {
    let (app, live) = app_with_optional_live_ch();
    assert!(
        live,
        "live CH required: METRILARK__CLICKHOUSE_QUERY__* must point at compose query_ro"
    );
    let fixture = seed(&app);
    let ids = fixture_ids(&fixture);
    let (_, project, environment) = ids;
    write_raw(&[
        raw_event_at(ids, Some(1), "pageview", "/Done", at(10, 23, 0)),
        raw_event_at(ids, Some(1), "pageview", "/Done", at(10, 23, 30)),
        raw_event_at(ids, Some(2), "pageview", "/Done", at(11, 8, 0)),
        raw_event_at(ids, Some(3), "pageview", "/Done", at(11, 21, 30)),
        raw_event_at(ids, Some(4), "pageview", "/Done", at(11, 22, 30)),
    ])
    .await;
    for day in [10, 11] {
        build_day(
            project,
            environment,
            NaiveDate::from_ymd_opt(2026, 11, day).unwrap(),
        )
        .await;
    }
    let (router, _) = http::router(app);
    set_clock(Some(at(12, 10, 0)));
    let goal = create_goal(
        &router,
        &fixture,
        json!({"name": "Done", "match": {"type": "pageview", "path": "/Done"}}),
    )
    .await;
    let overview = |query: &str| overview_path(&fixture.home_org, &fixture.project, query);

    let (status, plain, _) = json_response(
        &router,
        Method::GET,
        &overview(KYIV_TODAY_COMPARED),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plain}");
    let (status, with_goal, _) = json_response(
        &router,
        Method::GET,
        &overview(&format!("{KYIV_TODAY_COMPARED}&goal_id={goal}")),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{with_goal}");

    // The KPI does not change with goal_id, previous values included; the
    // previous Kyiv 11.11 up to the cut comes from agg_15m (e1–e3).
    assert_eq!(kpi(&with_goal), kpi(&plain), "{with_goal}\n{plain}");
    assert_eq!(
        goal_metric(&plain, "pageviews").expect("pageviews")["previous"],
        3
    );

    let events = goal_metric(&with_goal, "goal_events").expect("goal_events");
    assert_eq!(events["value"], 1, "{with_goal}");
    assert_eq!(events["previous"], 3, "{with_goal}");
    let conversion = goal_metric(&with_goal, "conversion_rate").expect("conversion_rate");
    assert!(conversion["value"].is_null(), "{with_goal}");
    assert_eq!(conversion["reason"], "timezone_differs_from_project");

    // getGoalsReport reads the same cells.
    let (status, goals, _) = json_response(
        &router,
        Method::GET,
        &goals_path(&fixture.home_org, &fixture.project, KYIV_TODAY_COMPARED),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{goals}");
    let row = &goals["data"]["goals"]["rows"][0];
    assert_eq!(row["goal_id"], goal.as_str(), "{goals}");
    assert_eq!(row["metrics"][0]["key"], "goal_events");
    assert_eq!(row["metrics"][0]["value"], 1, "{goals}");
    assert_eq!(row["metrics"][0]["previous"], 3, "{goals}");

    // The breakdown with the goal reads the same report dates (3-10 S4):
    // its goal_events over the rows and `(other)` are the overview's, on
    // both sides, and its rows count the same events.
    let breakdown = breakdown_path(
        &fixture.home_org,
        &fixture.project,
        "path",
        &format!("{KYIV_TODAY_COMPARED}&goal_id={goal}"),
    );
    let (status, rows, _) = json_response(&router, Method::GET, &breakdown, &fixture.viewer).await;
    assert_eq!(status, StatusCode::OK, "{rows}");
    let shown = rows["data"]["breakdown"]["rows"].as_array().expect("rows");
    let other = &rows["data"]["breakdown"]["other"];
    let goal_events_of = |row: &Value| {
        row["metrics"]
            .as_array()
            .expect("metrics")
            .iter()
            .find(|m| m["key"] == "goal_events")
            .cloned()
            .expect("goal_events")
    };
    let total = |field: &str| -> u64 {
        shown
            .iter()
            .chain((!other.is_null()).then_some(other))
            .map(|row| goal_events_of(row)[field].as_u64().expect("count"))
            .sum()
    };
    assert_eq!(json!(total("value")), events["value"], "{rows}");
    assert_eq!(json!(total("previous")), events["previous"], "{rows}");
    let done = &shown[0];
    assert_eq!(done["value"], "/Done", "{rows}");
    assert_eq!(done["metrics"][2]["key"], "pageviews");
    assert_eq!(done["metrics"][2]["value"], 1, "{rows}");
    assert_eq!(done["metrics"][2]["previous"], 3, "{rows}");
    assert_eq!(
        done["metrics"][5]["reason"], "timezone_differs_from_project",
        "{rows}"
    );

    // Without goal_id the breakdown reads the same report dates (S10c): by
    // analytic day /Done would be 0 now (no analytic 12.11) and 1 before.
    let plain = breakdown_path(
        &fixture.home_org,
        &fixture.project,
        "path",
        KYIV_TODAY_COMPARED,
    );
    let (status, rows, _) = json_response(&router, Method::GET, &plain, &fixture.viewer).await;
    assert_eq!(status, StatusCode::OK, "{rows}");
    let done = &rows["data"]["breakdown"]["rows"][0];
    assert_eq!(done["value"], "/Done", "{rows}");
    assert_eq!(row_metric(done, "pageviews")["value"], 1, "{rows}");
    assert_eq!(row_metric(done, "pageviews")["previous"], 3, "{rows}");
    // e1 and e2 are one visit dated Kyiv 11.11 by its first event.
    assert_eq!(row_metric(done, "visits")["value"], 1, "{rows}");
    assert_eq!(row_metric(done, "visits")["previous"], 2, "{rows}");

    // Raw gone before 11.11: the previous Kyiv 11.11 needs analytic 10.11,
    // so the comparison is refused; Kyiv 12.11 lies wholly in kept raw.
    seed_raw_floor(&fixture, "2026-11-11");
    let (status, rows, _) = json_response(&router, Method::GET, &plain, &fixture.viewer).await;
    assert_eq!(status, StatusCode::OK, "{rows}");
    assert_eq!(rows["errors"][0]["code"], "raw_not_retained", "{rows}");
    assert_eq!(rows["errors"][0]["block"], "comparison", "{rows}");
    let done = &rows["data"]["breakdown"]["rows"][0];
    assert_eq!(row_metric(done, "pageviews")["value"], 1, "{rows}");
    set_clock(None);
}
