//! 3-05 S6: `getOverviewReport` with `goal_id` (OpenAPI `GoalQuery`,
//! metrics.md «Метрики», «Цели и конверсия»).
//!
//! Refusals need no ClickHouse: a malformed `goal_id` is 422, a missing goal
//! or a goal of another project is 404 `not_found`, a goal of this project
//! reaches the ClickHouse path. The live case writes golden 26's day into
//! `events_raw` of a fresh project (today, so the day routes to raw) and reads
//! the overview back: browser goals carry `conversion_rate` with numerator and
//! denominator, the server goal `null` with `no_visitor_identity`, and an
//! overview without `goal_id` carries neither metric.
use super::{
    Fixture, app, app_with_optional_live_ch, assert_field, breakdown_path, json_response,
    overview_path, psql_scalar, seed,
};
use crate::{dto, http};
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use metrilark_processing::mapping::{BillClass, DeviceType, RawEvent, RawTarget, SourceClass};
use metrilark_processing::write::AnalyticsWriter;
use metrilark_query::set_clock;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const TODAY: &str = "environment=production&from=2026-11-11&to=2026-11-11";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()
}

fn goal_query(base: &str, goal: &str) -> String {
    format!("{base}&goal_id={goal}")
}

pub(super) async fn create_goal(router: &axum::Router, fixture: &Fixture, body: Value) -> String {
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "/api/v1/orgs/{}/projects/{}/goals",
            fixture.home_org, fixture.project
        ))
        .header("cookie", &fixture.admin.cookie)
        .header("origin", "http://127.0.0.1")
        .header("x-csrf-token", &fixture.admin.csrf)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).expect("body")))
        .expect("request");
    let response = router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    let parsed: Value = serde_json::from_slice(&bytes).expect("JSON");
    assert_eq!(status, StatusCode::CREATED, "{parsed}");
    parsed["id"].as_str().expect("goal id").to_owned()
}

/// A goal of a second project in the same organization (superuser fixture).
fn seed_other_project_goal(fixture: &Fixture) -> String {
    let project = dto::parse_id("prj", &fixture.project).expect("project");
    let id = psql_scalar(
        &format!(
            "WITH other AS (INSERT INTO public.project (organization_id,name,timezone) \
             SELECT organization_id,'Other site','Etc/UTC' FROM public.project WHERE id='{project}' \
             RETURNING id) \
             INSERT INTO public.goal (project_id,definition) \
             SELECT id,'{{\"name\":\"Other\",\"match\":{{\"type\":\"event\",\"name\":\"signup\"}}}}'::jsonb \
             FROM other RETURNING id"
        ),
        "postgres",
    );
    dto::typeid("goal", Uuid::parse_str(&id).expect("goal UUID"))
}

pub(super) fn goal_metric<'a>(body: &'a Value, key: &str) -> Option<&'a Value> {
    body["data"]["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .find(|m| m["key"] == key)
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn overview_goal_id_refusals_come_before_clickhouse() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    set_clock(Some(now()));
    let own = create_goal(
        &router,
        &fixture,
        json!({"name": "Signup", "match": {"type": "event", "name": "signup"}}),
    )
    .await;
    let other = seed_other_project_goal(&fixture);
    let missing = dto::typeid(
        "goal",
        Uuid::from_u128(0x0190_f5c2_0000_7000_8000_0000_dead_beef),
    );
    let overview = |query: String| overview_path(&fixture.home_org, &fixture.project, &query);
    let breakdown =
        |query: String| breakdown_path(&fixture.home_org, &fixture.project, "path", &query);

    // Overview and breakdown read goal_id the same way.
    let reports: [&dyn Fn(String) -> String; 2] = [&overview, &breakdown];
    for path in reports {
        let (status, body, _) = json_response(
            &router,
            Method::GET,
            &path(goal_query(TODAY, "signup")),
            &fixture.viewer,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_field(&body, "query.goal_id", "invalid_format");

        for goal in [&missing, &other] {
            let (status, body, _) = json_response(
                &router,
                Method::GET,
                &path(goal_query(TODAY, goal)),
                &fixture.viewer,
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{goal}: {body}");
            assert_eq!(body["code"], "not_found", "{body}");
        }
    }

    // Own goal passes the lookup and reaches ClickHouse (absent here → 503).
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &overview(goal_query(TODAY, &own)),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "temporarily_unavailable", "{body}");
    set_clock(None);
}

fn raw_event(
    fixture_ids: (Uuid, Uuid, Uuid),
    visitor: Option<u64>,
    name: &str,
    path: &str,
    minute: i64,
) -> RawEvent {
    let at = Utc.with_ymd_and_hms(2026, 11, 11, 9, 0, 0).unwrap() + Duration::minutes(minute);
    raw_event_at(fixture_ids, visitor, name, path, at)
}

/// One `events_raw` row of a project in `Etc/UTC` accepted at `at`
/// (`analytic_date` is its UTC date).
pub(super) fn raw_event_at(
    fixture_ids: (Uuid, Uuid, Uuid),
    visitor: Option<u64>,
    name: &str,
    path: &str,
    at: DateTime<Utc>,
) -> RawEvent {
    let (organization_id, project_id, environment_id) = fixture_ids;
    RawEvent {
        organization_id,
        project_id,
        environment_id,
        generation: 1,
        source_class: if visitor.is_some() {
            SourceClass::PublicBrowser
        } else {
            SourceClass::TrustedServer
        },
        event_id: Uuid::new_v4().to_string(),
        accepted_at: at,
        analytic_date: at.date_naive(),
        project_tz: "Etc/UTC".into(),
        batch_index: 0,
        journal_txid: 1,
        journal_seq: at.timestamp(),
        ver: 1,
        mapping_v: 1,
        schema_version: 1,
        cleaner_version: 1,
        config_version: 1,
        visitor_id: visitor,
        name: name.into(),
        occurred_at: at,
        t_raw: at,
        late: false,
        clock_skew: false,
        host: "example.com".into(),
        path: path.into(),
        referrer_host: String::new(),
        referrer_source: String::new(),
        utm_source: String::new(),
        utm_medium: String::new(),
        utm_campaign: String::new(),
        utm_term: String::new(),
        utm_content: String::new(),
        r#ref: String::new(),
        browser: String::new(),
        os: String::new(),
        browser_major: 0,
        os_major: 0,
        device_type: DeviceType::Desktop,
        properties: Default::default(),
        redacted_rules: Default::default(),
        redacted_keys: Default::default(),
        removed_keys: Vec::new(),
        has_business_key: false,
        bill_class: BillClass::Billable,
        pageview_id: String::new(),
        engaged_ms: 0,
    }
}

/// `(organization, project, production environment)` of the fixture.
pub(super) fn fixture_ids(fixture: &Fixture) -> (Uuid, Uuid, Uuid) {
    let project = dto::parse_id("prj", &fixture.project).expect("project");
    let org = dto::parse_id("org", &fixture.home_org).expect("org");
    let environment = Uuid::parse_str(&psql_scalar(
        &format!(
            "SELECT id FROM public.environment WHERE project_id='{project}' AND kind='production'"
        ),
        "postgres",
    ))
    .expect("environment UUID");
    (org, project, environment)
}

/// Rows into `events_raw` under the CI ClickHouse writer.
pub(super) async fn write_raw(rows: &[RawEvent]) {
    let settings = metrilark_core::config::Settings::load().expect("settings");
    let writer = metrilark_storage::clickhouse::client(&settings.clickhouse)
        .expect("ClickHouse writer client from METRILARK__CLICKHOUSE__*");
    AnalyticsWriter::new(writer)
        .insert_raw(RawTarget::Production.table(), rows)
        .await
        .expect("events_raw insert must succeed against the CI ClickHouse");
}

/// Golden 26's day in `events_raw` of this fixture's production environment:
/// v1 /Done ×2 and signup ×2, v2 /done, two server signups.
pub(super) async fn write_golden_26_day(fixture: &Fixture) {
    let ids = fixture_ids(fixture);
    let rows = vec![
        raw_event(ids, Some(1), "pageview", "/Done", 0),
        raw_event(ids, Some(1), "pageview", "/Done", 1),
        raw_event(ids, Some(2), "pageview", "/done", 2),
        raw_event(ids, Some(1), "signup", "/", 3),
        raw_event(ids, Some(1), "signup", "/", 4),
        raw_event(ids, None, "signup", "/", 5),
        raw_event(ids, None, "signup", "/", 6),
    ];
    write_raw(&rows).await;
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live ClickHouse"]
async fn overview_goal_id_against_live_clickhouse() {
    let (app, live) = app_with_optional_live_ch();
    assert!(
        live,
        "live CH required: METRILARK__CLICKHOUSE_QUERY__* must point at compose query_ro"
    );
    let fixture = seed(&app);
    write_golden_26_day(&fixture).await;
    let (router, _) = http::router(app);
    set_clock(Some(now()));
    let page = create_goal(
        &router,
        &fixture,
        json!({"name": "Done", "match": {"type": "pageview", "path": "/Done"}}),
    )
    .await;
    let browser = create_goal(
        &router,
        &fixture,
        json!({"name": "Signup", "match": {"type": "event", "name": "signup"}}),
    )
    .await;
    let server = create_goal(
        &router,
        &fixture,
        json!({"name": "Paid", "match": {"type": "event", "name": "signup", "source_class": "trusted_server"}}),
    )
    .await;
    let overview = |query: String| overview_path(&fixture.home_org, &fixture.project, &query);

    // No goal_id: the 3-04 overview, neither goal metric.
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &overview(TODAY.into()),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        goal_metric(&body, "visitors").expect("visitors")["value"],
        2
    );
    assert!(goal_metric(&body, "conversion_rate").is_none(), "{body}");
    assert!(goal_metric(&body, "goal_events").is_none(), "{body}");

    let browser_conversion = json!({
        "key": "conversion_rate", "unit": "fraction", "value": 0.5, "estimate": true,
        "suppressed": false, "numerator": 1, "denominator": 2, "low_sample": true
    });
    for goal in [&page, &browser] {
        let (status, body, _) = json_response(
            &router,
            Method::GET,
            &overview(goal_query(TODAY, goal)),
            &fixture.viewer,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{goal}: {body}");
        let keys: Vec<&str> = body["data"]["metrics"]
            .as_array()
            .expect("metrics")
            .iter()
            .filter_map(|m| m["key"].as_str())
            .collect();
        assert_eq!(
            &keys[keys.len() - 2..],
            ["conversion_rate", "goal_events"],
            "{body}"
        );
        assert_eq!(
            goal_metric(&body, "conversion_rate"),
            Some(&browser_conversion),
            "{goal}: {body}"
        );
        assert_eq!(
            goal_metric(&body, "goal_events"),
            Some(&json!({
                "key": "goal_events", "unit": "count", "value": 2,
                "estimate": false, "suppressed": false
            })),
            "{goal}: {body}"
        );
    }

    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &overview(goal_query(TODAY, &server)),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        goal_metric(&body, "conversion_rate"),
        Some(&json!({
            "key": "conversion_rate", "unit": "fraction", "value": null, "estimate": true,
            "suppressed": false, "reason": "no_visitor_identity"
        })),
        "{body}"
    );
    assert_eq!(
        goal_metric(&body, "goal_events").expect("goal_events")["value"],
        2
    );

    // Comparison with an empty previous day: previous 0/0, no baseline.
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &overview(goal_query(
            &format!("{TODAY}&compare=previous_period"),
            &page,
        )),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["comparison"]["from"], "2026-11-10", "{body}");
    let conversion = goal_metric(&body, "conversion_rate").expect("conversion_rate");
    assert_eq!(conversion["value"], 0.5, "{body}");
    assert!(conversion["previous"].is_null(), "{body}");
    assert_eq!(conversion["previous_reason"], "no_denominator", "{body}");
    assert_eq!(conversion["previous_numerator"], 0, "{body}");
    assert_eq!(conversion["previous_denominator"], 0, "{body}");
    assert_eq!(conversion["change_reason"], "no_baseline", "{body}");
    let events = goal_metric(&body, "goal_events").expect("goal_events");
    assert_eq!(events["previous"], 0, "{body}");
    assert_eq!(events["change_reason"], "no_baseline", "{body}");

    // Breakdown rows with goal_id (3-10 S4, `http_tests::breakdown_goal`)
    // carry both goal metrics after the counters of every row.
    let breakdown =
        |query: String| breakdown_path(&fixture.home_org, &fixture.project, "path", &query);
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &breakdown(goal_query(TODAY, &page)),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["data"]["breakdown"]["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .all(|row| {
                let keys: Vec<&str> = row["metrics"]
                    .as_array()
                    .expect("metrics")
                    .iter()
                    .filter_map(|m| m["key"].as_str())
                    .collect();
                keys[keys.len() - 2..] == ["conversion_rate", "goal_events"]
            }),
        "{body}"
    );
    // Without goal_id the breakdown is the 3-04 one.
    let (status, body, _) = json_response(
        &router,
        Method::GET,
        &breakdown(TODAY.into()),
        &fixture.viewer,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = body["data"]["breakdown"]["rows"].as_array().expect("rows");
    assert!(rows.iter().any(|row| row["value"] == "/Done"), "{body}");
    assert!(
        rows.iter().all(|row| row["metrics"]
            .as_array()
            .expect("metrics")
            .iter()
            .all(|m| m["key"] != "conversion_rate" && m["key"] != "goal_events")),
        "{body}"
    );
    set_clock(None);
}
