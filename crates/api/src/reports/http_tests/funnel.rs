//! `getFunnelReport` refusals before ClickHouse.

use super::seeds::seed_probable_identifier_key;
use super::{
    app, assert_filter_not_allowed, create_funnel, funnel_report_path, json_response, seed,
    seed_raw_floor, urlencoding_lite, valid_period_query,
};
use crate::{dto, http};
use axum::http::{Method, StatusCode};
use chrono::{TimeZone, Utc};
use metrilark_query::set_clock;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn funnel_report_raw_not_retained_before_clickhouse() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    set_clock(Some(Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()));
    let funnel_id = create_funnel(&router, &fixture).await;
    seed_raw_floor(&fixture, "2026-11-05");
    let report = |query: &'static str| {
        funnel_report_path(&fixture.home_org, &fixture.project, &funnel_id, query)
    };
    // Wholly before raw_floor_date: 422 without ClickHouse, no allowed_period.
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &report("environment=production&from=2026-11-01&to=2026-11-04"),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "raw_not_retained", "{body}");
    assert!(body["details"]["allowed_period"].is_null(), "{body}");
    // Starting before it: `allowed_period` is clipped by the row budget of
    // the retained days (S5-2, as getRangeEstimate), so the day markers are
    // read first — 503 here, ClickHouse is absent.
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &report("environment=production&from=2026-11-01&to=2026-11-10"),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");

    // Order: an unknown funnel is 404 before the raw_not_retained verdict.
    let unknown = dto::typeid(
        "fnl",
        Uuid::from_u128(0x0190_f5c2_0000_7000_8000_0000_dead_beef),
    );
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &funnel_report_path(
            &fixture.home_org,
            &fixture.project,
            &unknown,
            "environment=production&from=2026-11-01&to=2026-11-10",
        ),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found", "{body}");
    set_clock(None);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn funnel_report_probable_identifier_filter_refused_after_save() {
    // Key flagged after funnel save → still 422 on each report request.
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    set_clock(Some(Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()));
    let funnel_id = create_funnel(&router, &fixture).await;
    seed_probable_identifier_key(&fixture, "email");
    let filter_query = format!(
        "{}&filter={}",
        valid_period_query(),
        urlencoding_lite("prop:email:is:a@b.test")
    );
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &funnel_report_path(
            &fixture.home_org,
            &fixture.project,
            &funnel_id,
            &filter_query,
        ),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_filter_not_allowed(&body, "query.filter[0]");
    set_clock(None);
}
