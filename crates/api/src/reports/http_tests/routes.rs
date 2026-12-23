//! Report routes: a foreign organization, closed validation codes, the
//! built-in dimension list and the viewer/admin matrix.

use super::{
    app, approve_path, assert_field, breakdown_path, deny_path, dimensions_path, goals_path,
    json_response, overview_path, seed, valid_period_query,
};
use crate::http;
use axum::http::{Method, StatusCode};
use chrono::{TimeZone, Utc};
use metrilark_query::{builtin_dimensions, set_clock};

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn report_routes_refuse_foreign_org_as_not_member() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let paths = [
        dimensions_path(&fixture.foreign_org, &fixture.project),
        overview_path(&fixture.foreign_org, &fixture.project, valid_period_query()),
        breakdown_path(
            &fixture.foreign_org,
            &fixture.project,
            "path",
            valid_period_query(),
        ),
        goals_path(&fixture.foreign_org, &fixture.project, valid_period_query()),
    ];
    // Owner belongs to the foreign org too; viewer/admin do not.
    for path in paths {
        let (status, body, _) = json_response(&router, Method::GET, &path, &fixture.viewer).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(body["code"], "not_member", "{path}: {body}");
    }
    for path in [
        approve_path(&fixture.foreign_org, &fixture.project),
        deny_path(&fixture.foreign_org, &fixture.project),
    ] {
        let (status, body, _) = json_response(&router, Method::POST, &path, &fixture.admin).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(body["code"], "not_member", "{path}: {body}");
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn report_query_validation_and_stub_unavailable_use_closed_codes() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    set_clock(Some(Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()));

    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &overview_path(
            &fixture.home_org,
            &fixture.project,
            "environment=production&from=2026-11-01&to=2026-11-10&timezone=CET",
        ),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_field(&body, "query.timezone", "timezone_unsupported");

    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &overview_path(
            &fixture.home_org,
            &fixture.project,
            "environment=production&from=2026-11-10&to=2026-11-01",
        ),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_field(&body, "query.from", "from_after_to");

    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &overview_path(
            &fixture.home_org,
            &fixture.project,
            "environment=production&from=2024-01-01&to=2026-11-10",
        ),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_field(&body, "query.from", "period_too_long");

    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &overview_path(
            &fixture.home_org,
            &fixture.project,
            "environment=production&from=2026-11-12&to=2026-11-12",
        ),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_field(&body, "query.from", "period_in_future");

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
    ] {
        let (status, body, retry) =
            json_response(&router, Method::GET, &path, &fixture.viewer).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{name}");
        assert_eq!(body["code"], "temporarily_unavailable", "{name}: {body}");
        assert!(body.get("details").is_none(), "{name} must stay closed");
        assert_eq!(retry.as_deref(), Some("1"), "{name} Retry-After");
    }

    set_clock(None);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn list_dimensions_returns_builtin_dimension_list_for_viewer() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &dimensions_path(&fixture.home_org, &fixture.project),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let keys: Vec<_> = body
        .as_object()
        .expect("object")
        .keys()
        .map(|k| k.as_str())
        .collect();
    assert_eq!(keys, vec!["items"], "DimensionList allows only items");
    let items = body["items"].as_array().expect("items");
    let expected_dims = builtin_dimensions();
    assert_eq!(items.len(), expected_dims.len());
    for (item, expected) in items.iter().zip(expected_dims.iter()) {
        assert_eq!(item["dimension"], expected.dimension);
        assert_eq!(
            item["scope"],
            match expected.scope {
                metrilark_query::DimensionScope::Event => "event",
                metrilark_query::DimensionScope::Visit => "visit",
            }
        );
        assert_eq!(item["filterable"], expected.filterable);
        assert!(item.get("reason").is_none());
        for key in item.as_object().expect("DimensionInfo").keys() {
            assert!(
                matches!(
                    key.as_str(),
                    "dimension" | "scope" | "filterable" | "funnel_filterable" | "reason"
                ),
                "unexpected DimensionInfo key {key}"
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn report_matrix_viewer_and_admin_outcomes() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    set_clock(Some(Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()));

    // Viewer: report GETs admitted (stub 503 / 200), approve/deny refused.
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &dimensions_path(&fixture.home_org, &fixture.project),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["items"].as_array().is_some());

    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &overview_path(&fixture.home_org, &fixture.project, valid_period_query()),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "temporarily_unavailable");

    for path in [
        approve_path(&fixture.home_org, &fixture.project),
        deny_path(&fixture.home_org, &fixture.project),
    ] {
        let (status, body, _) = json_response(&router, Method::POST, &path, &fixture.viewer).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(body["code"], "insufficient_role", "{path}: {body}");
        assert_eq!(body["details"]["required_role"], "admin");
    }

    // Admin: same GETs admitted; approve/deny run real settings logic.
    let (status, _, _) = json_response(
        &router,
        Method::GET,
        &dimensions_path(&fixture.home_org, &fixture.project),
        &fixture.admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body, _) = json_response(
        &router,
        Method::POST,
        &deny_path(&fixture.home_org, &fixture.project),
        &fixture.admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["property_denylist"]
            .as_array()
            .expect("denylist")
            .iter()
            .any(|v| v.as_str() == Some("plan")),
        "{body}"
    );
    assert!(body["config_version"].as_i64().expect("version") >= 2);

    let (status, body, _) = json_response(
        &router,
        Method::POST,
        &approve_path(&fixture.home_org, &fixture.project),
        &fixture.admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["property_denylist"]
            .as_array()
            .expect("denylist")
            .iter()
            .all(|v| v.as_str() != Some("plan")),
        "{body}"
    );

    set_clock(None);
}
