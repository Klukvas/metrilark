//! Overview and breakdown without a goal: a foreign timezone, and the
//! answers against live ClickHouse.

use super::{
    app, app_with_optional_live_ch, breakdown_path, create_funnel, funnel_report_path, goals_path,
    json_response, overview_path, seed, seed_full_period_gap, valid_period_query,
};
use crate::http;
use axum::http::{Method, StatusCode};
use chrono::{TimeZone, Utc};
use metrilark_query::set_clock;
use metrilark_storage::report_ch::{RawTable, ReportEnvironment};
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn foreign_timezone_overview_and_breakdown_reach_unavailable_not_validation() {
    // Debt 2a HTTP: zone ≠ UTC and ≠ project (Etc/UTC) — Europe/Kyiv reaches
    // the CH path (503 with stub). Counter asserts: collect::foreign_kyiv_*;
    // foreign breakdown routing → raw (form_requires_past_raw + load path).
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    set_clock(Some(Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()));
    let q = "environment=production&from=2026-11-01&to=2026-11-10&timezone=Europe/Kyiv";
    for (name, path) in [
        (
            "getOverviewReport",
            overview_path(&fixture.home_org, &fixture.project, q),
        ),
        (
            "getBreakdownReport",
            breakdown_path(&fixture.home_org, &fixture.project, "browser", q),
        ),
    ] {
        let (status, body, retry) =
            json_response(&router, Method::GET, &path, &fixture.viewer).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{name}: {body}");
        assert_eq!(body["code"], "temporarily_unavailable", "{name}");
        assert_eq!(retry.as_deref(), Some("1"), "{name}");
    }
    set_clock(None);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live query_ro ClickHouse"]
async fn overview_and_breakdown_http_against_live_clickhouse() {
    // Fail-closed: response-schemas applies CH migrations (same as
    // clickhouse-schema) before auth_ci; missing URL/schema/templates → panic.
    let (app, live) = app_with_optional_live_ch();
    assert!(
        live,
        "live CH required: METRILARK__CLICKHOUSE_QUERY__* must point at compose query_ro \
         (response-schemas / clickhouse-schema apply migrations first)"
    );
    let client = app.query_ch.as_ref().expect("live");
    metrilark_storage::report_ch::ping(client)
        .await
        .expect("query_ro ping");
    let settings = metrilark_core::config::Settings::load().expect("settings");
    let day = chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
    metrilark_storage::report_ch::load_day_facts(
        client,
        Uuid::nil(),
        Uuid::nil(),
        1,
        day,
        day,
        &settings.processing.stream,
    )
    .await
    .expect(
        "query templates must succeed — apply ClickHouse migrations in the CI step \
         (response-schemas / clickhouse-schema)",
    );
    // Goals template must be reachable (fail-closed if CH schema/template missing).
    metrilark_storage::report_ch::load_agg_dim_goals(
        client,
        Uuid::nil(),
        Uuid::nil(),
        1,
        day,
        day,
        "path",
    )
    .await
    .expect("agg_dim_goals template must succeed against live query_ro");
    // Raw day templates of both raw tables (fail-closed).
    for raw in [RawTable::Production, RawTable::Staging] {
        let environment = ReportEnvironment {
            id: Uuid::nil(),
            raw,
        };
        metrilark_storage::report_ch::load_raw_events(
            client,
            Uuid::nil(),
            environment,
            1,
            day,
            &std::collections::BTreeSet::new(),
            None,
        )
        .await
        .expect("raw_day template must succeed against live query_ro");
        // Narrow funnel_day template (fail-closed).
        metrilark_storage::report_ch::load_funnel_events(
            client,
            Uuid::nil(),
            environment,
            1,
            day,
            None,
        )
        .await
        .expect("funnel_day template must succeed against live query_ro");
    }
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    set_clock(Some(Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()));
    let funnel_id = create_funnel(&router, &fixture).await;
    for (name, path) in [
        (
            "getOverviewReport",
            overview_path(&fixture.home_org, &fixture.project, valid_period_query()),
        ),
        (
            "getBreakdownReport",
            breakdown_path(
                &fixture.home_org,
                &fixture.project,
                "browser",
                valid_period_query(),
            ),
        ),
        (
            "getGoalsReport",
            goals_path(&fixture.home_org, &fixture.project, valid_period_query()),
        ),
        (
            "getFunnelReport",
            funnel_report_path(
                &fixture.home_org,
                &fixture.project,
                &funnel_id,
                valid_period_query(),
            ),
        ),
    ] {
        let (status, body, _) = json_response(&router, Method::GET, &path, &fixture.viewer).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{name}: live CH must not 503; body={body}"
        );
        assert!(body.get("data").is_some(), "{name}: {body}");
        assert!(body.get("scope").is_some(), "{name}: {body}");
    }

    // Foreign TZ → funnel null (metrics.md); project timezone is Etc/UTC.
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &funnel_report_path(
            &fixture.home_org,
            &fixture.project,
            &funnel_id,
            "environment=production&from=2026-11-01&to=2026-11-10&timezone=Europe/Kyiv",
        ),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "foreign TZ funnel: {body}");
    assert!(body["data"]["funnel"]["steps"].is_null(), "{body}");
    assert_eq!(
        body["data"]["funnel"]["reason"],
        "timezone_differs_from_project"
    );
    assert!(body["data"]["funnel"].get("numerator").is_none());

    // Full period gap → data_unavailable without numerator (priority over TZ).
    seed_full_period_gap(&fixture);
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &funnel_report_path(
            &fixture.home_org,
            &fixture.project,
            &funnel_id,
            "environment=production&from=2026-11-01&to=2026-11-10&timezone=Europe/Kyiv",
        ),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "gap funnel: {body}");
    assert!(body["data"]["funnel"]["steps"].is_null(), "{body}");
    assert_eq!(body["data"]["funnel"]["reason"], "data_unavailable");
    assert!(body["data"]["funnel"].get("numerator").is_none());
    assert!(body["data"]["funnel"].get("denominator").is_none());
    assert!(body["data"]["funnel"].get("low_sample").is_none());
    set_clock(None);
}
