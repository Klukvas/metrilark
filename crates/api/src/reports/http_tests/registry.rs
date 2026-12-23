//! The property-key registry through the report routes: held and excluded
//! keys, approve/deny and the flag mail.

use super::seeds::{seed_deleted_property_key, seed_live_property_keys_at_limit};
use super::{
    app, assert_filter_not_allowed, breakdown_path, deny_path, dimensions_path,
    exclude_via_registry_job, json_response, overview_path, property_action_path, psql_scalar,
    seed, seed_registry, settings, urlencoding_lite, valid_period_query,
};
use crate::{dto, http};
use axum::http::{Method, StatusCode};
use chrono::{NaiveDate, TimeZone, Utc};
use clickhouse::Client as ClickHouseClient;
use metrilark_processing::{
    EVENT_NAMES_DAILY_LIMIT, ObservedEventName, ObservedPropertyKey, RegistryJobs,
};
use metrilark_query::set_clock;
use metrilark_storage::postgres;
use uuid::Uuid;

fn outbox_count(project: Uuid, kind: &str) -> i64 {
    psql_scalar(
        &format!(
            "SELECT count(*)::text FROM public.notification_outbox \
             WHERE project_id='{project}' AND kind='{kind}'"
        ),
        "postgres",
    )
    .parse()
    .expect("outbox count")
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn list_dimensions_merges_registry_and_hides_held() {
    let app = app();
    let fixture = seed(&app);
    seed_registry(&fixture);
    exclude_via_registry_job(&fixture, "session_hash").await;
    let (router, _) = http::router(app);

    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &dimensions_path(&fixture.home_org, &fixture.project),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    let dims: Vec<&str> = items
        .iter()
        .filter_map(|i| i["dimension"].as_str())
        .collect();
    assert!(dims.contains(&"prop:plan"), "{dims:?}");
    assert!(dims.contains(&"prop:session_hash"), "{dims:?}");
    assert!(!dims.contains(&"prop:held_key"), "{dims:?}");
    let excluded = items
        .iter()
        .find(|i| i["dimension"] == "prop:session_hash")
        .expect("excluded");
    assert_eq!(excluded["filterable"], false);
    assert_eq!(excluded["reason"], "excluded");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn excluded_prop_dimension_and_filter_return_filter_not_allowed() {
    let app = app();
    let fixture = seed(&app);
    seed_registry(&fixture);
    exclude_via_registry_job(&fixture, "session_hash").await;
    let (router, _) = http::router(app);
    set_clock(Some(Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()));

    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &breakdown_path(
            &fixture.home_org,
            &fixture.project,
            "prop:session_hash",
            valid_period_query(),
        ),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_filter_not_allowed(&body, "path.dimension");

    // The dashboard's client percent-encodes the path parameter: the same
    // dimension, not a malformed one (the 4-13 B1 stand run found the 422).
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &breakdown_path(
            &fixture.home_org,
            &fixture.project,
            "prop%3Asession_hash",
            valid_period_query(),
        ),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_filter_not_allowed(&body, "path.dimension");

    let filter_query = format!(
        "{}&filter={}",
        valid_period_query(),
        urlencoding_lite("prop:session_hash:is:abc")
    );
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &overview_path(&fixture.home_org, &fixture.project, &filter_query),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_filter_not_allowed(&body, "query.filter[0]");

    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &breakdown_path(
            &fixture.home_org,
            &fixture.project,
            "prop:held_key",
            valid_period_query(),
        ),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_filter_not_allowed(&body, "path.dimension");

    set_clock(None);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn approve_deny_deleted_property_key_returns_invalid_state() {
    let app = app();
    let fixture = seed(&app);
    seed_deleted_property_key(&fixture);
    let (router, _) = http::router(app);

    for action in ["approve", "deny"] {
        let path = property_action_path(&fixture.home_org, &fixture.project, "gone", action);
        let (status, body, _) = json_response(&router, Method::POST, &path, &fixture.admin).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {body}");
        assert_eq!(body["code"], "invalid_state", "{path}: {body}");
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn deny_property_key_idempotent_keeps_config_version() {
    let app = app();
    let fixture = seed(&app);
    seed_registry(&fixture);
    let (router, _) = http::router(app);

    let (status, body, _) = json_response(
        &router,
        Method::POST,
        &deny_path(&fixture.home_org, &fixture.project),
        &fixture.admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let version = body["config_version"].as_i64().expect("version");

    let (status, body, _) = json_response(
        &router,
        Method::POST,
        &deny_path(&fixture.home_org, &fixture.project),
        &fixture.admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["config_version"].as_i64().expect("version"),
        version,
        "idempotent deny must not bump config_version"
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn registry_flag_mail_enqueues_once_per_flag_transition() {
    // Card 3-04 («Передано из 3-02»): one letter wave per flag transition;
    // repeats without newly_* enqueue nothing; a different kind enqueues again.
    let app = app();
    let fixture = seed(&app);
    seed_live_property_keys_at_limit(&fixture);
    let project = dto::parse_id("prj", &fixture.project).expect("project");
    let pool = postgres::lazy_pool(&settings("cp_collector"), "registry_flag_mail_http")
        .expect("cp_collector pool");
    let jobs = RegistryJobs::new(pool, ClickHouseClient::default());
    let day = NaiveDate::from_ymd_opt(2026, 11, 10).expect("day");
    let overflow = ObservedPropertyKey {
        project_id: project,
        key: "overflow_key".into(),
        events_7d: 10,
        max_daily_cardinality: 1,
        first_seen_on: day,
        last_seen_on: day,
        redacted_values_7d: 0,
    };
    let auto_denied = "registry.property_key_auto_denied";
    let first = jobs
        .apply_observed(std::slice::from_ref(&overflow), &[])
        .await
        .expect("first registry pass");
    assert_eq!(first.auto_denied, 1, "101st live key must auto_deny");
    assert_eq!(outbox_count(project, auto_denied), 2, "owner + admin");

    let second = jobs
        .apply_observed(std::slice::from_ref(&overflow), &[])
        .await
        .expect("second registry pass");
    assert_eq!(second.auto_denied, 0, "no transition on repeat");
    assert_eq!(
        outbox_count(project, auto_denied),
        2,
        "repeat without transition → 0 new rows"
    );

    let over_limit = "registry.event_names_over_daily_limit";
    let names = [ObservedEventName {
        project_id: project,
        name: "pageview".into(),
        events_7d: 10,
        source_class: "public_browser".into(),
        first_seen_on: day,
        last_seen_on: day,
        names_on_last_day: EVENT_NAMES_DAILY_LIMIT + 1,
    }];
    let third = jobs
        .apply_observed(&[], &names)
        .await
        .expect("third registry pass");
    assert_eq!(third.over_daily_limit_hooks, 1);
    assert_eq!(
        outbox_count(project, over_limit),
        2,
        "other flag kind → new owner+admin rows"
    );
    assert_eq!(
        outbox_count(project, auto_denied),
        2,
        "prior kind unchanged"
    );
}
