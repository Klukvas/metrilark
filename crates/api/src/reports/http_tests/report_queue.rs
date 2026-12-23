//! The organization and user report queues over HTTP: 429 with `Retry-After`
//! and the scope that refused, and no blocking of the registry list.

use super::{app, dimensions_path, json_response, overview_path, seed, valid_period_query};
use crate::{dto, http};
use axum::http::{Method, StatusCode};
use chrono::{TimeZone, Utc};
use metrilark_query::set_clock;

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn report_queue_overflow_returns_429_with_retry_after_five() {
    let app = app();
    let fixture = seed(&app);
    let org = dto::parse_id("org", &fixture.home_org).expect("home org");
    let _reserved = app
        .report_queue
        .reserve_admitted_for_test(
            org,
            super::super::queue::EXECUTING_PER_ORG + super::super::queue::QUEUED_PER_ORG,
        )
        .await;
    set_clock(Some(Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()));
    let (router, _) = http::router(app);
    let (status, body, retry) = json_response(
        &router,
        Method::GET,
        &overview_path(&fixture.home_org, &fixture.project, valid_period_query()),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["code"], "rate_limited", "{body}");
    assert_eq!(body["scope"], "organization", "{body}");
    assert_eq!(retry.as_deref(), Some("5"), "ADR-0004 §12 Retry-After 5");
    set_clock(None);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn user_cap_returns_429_scope_user() {
    let app = app();
    let fixture = seed(&app);
    let queue = app.report_queue.clone();
    let (router, _) = http::router(app);
    // The viewer's own user id, as the session resolves it.
    let (status, me, _) = json_response(&router, Method::GET, "/api/me", &fixture.viewer).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    let user = dto::parse_id("usr", me["id"].as_str().expect("user id")).expect("user id");
    // The viewer is busy with six reports of their own in other organizations.
    let _busy = queue
        .reserve_user_executing_for_test(user, super::super::queue::EXECUTING_PER_USER)
        .await;
    set_clock(Some(Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()));
    let (status, body, retry) = json_response(
        &router,
        Method::GET,
        &overview_path(&fixture.home_org, &fixture.project, valid_period_query()),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["code"], "rate_limited", "{body}");
    assert_eq!(body["scope"], "user", "{body}");
    assert_eq!(retry.as_deref(), Some("5"), "ADR-0004 §12 Retry-After 5");
    // Another member of the same organization is not held by the viewer's cap.
    let (status, _, _) = json_response(
        &router,
        Method::GET,
        &overview_path(&fixture.home_org, &fixture.project, valid_period_query()),
        &fixture.admin,
    )
    .await;
    assert_ne!(status, StatusCode::TOO_MANY_REQUESTS);
    set_clock(None);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn report_queue_saturation_does_not_block_list_dimensions() {
    // Isolation from ingestion is structural (separate process / Semaphore);
    // this checks the org report queue does not fence non-report query routes.
    let app = app();
    let fixture = seed(&app);
    let org = dto::parse_id("org", &fixture.home_org).expect("home org");
    let _reserved = app
        .report_queue
        .reserve_admitted_for_test(
            org,
            super::super::queue::EXECUTING_PER_ORG + super::super::queue::QUEUED_PER_ORG,
        )
        .await;
    let (router, _) = http::router(app);
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &dimensions_path(&fixture.home_org, &fixture.project),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["items"].as_array().is_some_and(|i| !i.is_empty()));
}
