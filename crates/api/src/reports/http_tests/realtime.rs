//! 3-10 S6: `getRealtimeReport` and the shared `reports_restoring` guard
//! (консилиум Q5).
//!
//! Without ClickHouse: 403/422 first, 503 `reports_restoring` for every
//! report operation that reads ClickHouse while a restore pause holds (S6-6),
//! then 503 `temporarily_unavailable`. Live: a window over this fixture's raw rows
//! under its own checkpoint stream, with a gap from the control plane.

use super::overview_goal::{fixture_ids, raw_event_at, write_raw};
use super::{
    Fixture, app, app_with_optional_live_ch, assert_field, json_response, psql_scalar, seed,
};
use crate::http;
use axum::http::{Method, StatusCode};
use chrono::{DateTime, Duration, TimeZone, Utc};
use metrilark_processing::mapping::{DeviceType, RawEvent, SourceClass};
use metrilark_query::set_clock;
use serde_json::{Value, json};
use std::time::Instant;
use uuid::Uuid;

/// A bootstrap checkpoint of `stream` (no journal position) at `processed_until`.
const CHECKPOINT_INSERT: &str = "INSERT INTO ingest_checkpoint \
     (dataset_id, activation_id, stream, journal_epoch, position_kind, processed_until, written_at) \
     SELECT {dataset:UUID}, {activation:UUID}, {stream:String}, 1, {kind:String}, \
     toDateTime64({processed_until:String}, 6, {utc:String}), now64(6)";

/// The class target of realtime (`aggregates_short`, metrics.md); a smoke
/// bound on a small fixture, not an SLO measurement.
const SHORT_CLASS_TARGET_MS: u128 = 1000;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 10, 1, 15).unwrap()
}

fn realtime_path(org: &str, project: &str, query: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/reports/realtime?{query}")
}

async fn realtime(router: &axum::Router, fixture: &Fixture, query: &str) -> (StatusCode, Value) {
    let path = realtime_path(&fixture.home_org, &fixture.project, query);
    let (status, body, _) = json_response(router, Method::GET, &path, &fixture.viewer).await;
    (status, body)
}

/// A `reports` restore pause, lifted on drop (even when an assert fails).
struct RestorePause;

impl RestorePause {
    fn hold() -> Self {
        psql_scalar(
            "INSERT INTO public.maintenance_pause (job, reason, actor) VALUES ('reports', '3-10 S6 http test', 'test')",
            "postgres",
        );
        Self
    }
}

impl Drop for RestorePause {
    fn drop(&mut self) {
        psql_scalar(
            "DELETE FROM public.maintenance_pause WHERE job = 'reports'",
            "postgres",
        );
    }
}

/// One request per report operation that reads ClickHouse, with a query
/// every handler accepts up to `report_context`. A new report operation
/// lands here by itself unless it is listed as not reading ClickHouse.
fn guarded_paths(fixture: &Fixture) -> Vec<String> {
    const QUERY: &str = "environment=production&from=2026-11-01&to=2026-11-10\
                         &report=overview&metric=visitors&interval=day";
    let funnel = crate::dto::typeid("fnl", Uuid::new_v4());
    crate::reports::REPORT_OPERATIONS
        .iter()
        .filter(|op| !crate::reports::NO_CLICKHOUSE_OPERATIONS.contains(&op.name))
        .map(|op| {
            assert_eq!(op.verb, "GET", "{}: a report read", op.name);
            let path = op
                .path
                .replace("{org_id}", &fixture.home_org)
                .replace("{project_id}", &fixture.project)
                .replace("{funnel_id}", &funnel)
                .replace("{dimension}", "path");
            assert!(!path.contains('{'), "{}: unfilled segment", op.name);
            format!("{path}?{QUERY}")
        })
        .collect()
}

async fn assert_503(router: &axum::Router, fixture: &Fixture, path: &str, code: &str) {
    let (status, body, retry) = json_response(router, Method::GET, path, &fixture.viewer).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}: {body}");
    assert_eq!(body["code"], code, "{path}: {body}");
    assert!(retry.is_some(), "{path}: 503 carries Retry-After");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn realtime_refusals_and_restoring_come_before_clickhouse() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    set_clock(Some(now()));

    let path = realtime_path(
        &fixture.foreign_org,
        &fixture.project,
        "environment=production",
    );
    let (status, body, _) = json_response(&router, Method::GET, &path, &fixture.viewer).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "not_member", "{body}");

    let (status, body) = realtime(&router, &fixture, "").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_field(&body, "query.environment", "required");
    let (status, body) = realtime(&router, &fixture, "environment=preview").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_field(&body, "query.environment", "invalid_format");

    // A restore pause: every report operation that reads ClickHouse answers
    // 503 `reports_restoring` with Retry-After (S6-6); the registry reads
    // do not.
    let reading = guarded_paths(&fixture);
    {
        let _pause = RestorePause::hold();
        for path in &reading {
            assert_503(&router, &fixture, path, "reports_restoring").await;
        }
        let dimensions = format!(
            "/api/v1/orgs/{}/projects/{}/dimensions?environment=production",
            fixture.home_org, fixture.project
        );
        let (status, body, _) =
            json_response(&router, Method::GET, &dimensions, &fixture.viewer).await;
        assert_eq!(status, StatusCode::OK, "registry reads stay open: {body}");
    }
    // Lifted: each goes on to its own answer (the unknown funnel is 404);
    // realtime and the estimate reach the CH 503.
    for path in &reading {
        let (_, body, _) = json_response(&router, Method::GET, path, &fixture.viewer).await;
        assert_ne!(body["code"], "reports_restoring", "{path}: {body}");
        if path.contains("/reports/realtime?") || path.contains("/reports/range-estimate?") {
            assert_503(&router, &fixture, path, "temporarily_unavailable").await;
        }
    }
    set_clock(None);
}

fn at(minute: u32, second: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 9, minute, second)
        .unwrap()
}

fn browser(
    ids: (Uuid, Uuid, Uuid),
    visitor: Option<u64>,
    path: &str,
    when: DateTime<Utc>,
) -> RawEvent {
    RawEvent {
        source_class: SourceClass::PublicBrowser,
        ..raw_event_at(ids, visitor, "pageview", path, when)
    }
}

/// Window 09:30–10:00 of 2026-11-11 (watermark 10:00:44, now 10:01:15).
fn window_rows(fixture: &Fixture) -> Vec<RawEvent> {
    let ids = fixture_ids(fixture);
    let google_entry = RawEvent {
        referrer_host: "google.com".into(),
        referrer_source: "Google".into(),
        ..browser(ids, Some(7001), "/start", at(10, 0))
    };
    let custom_keep = RawEvent {
        name: "keep".into(),
        ..browser(ids, Some(7001), "/start", at(25, 0))
    };
    let bot = RawEvent {
        device_type: DeviceType::Bot,
        ..browser(ids, Some(7003), "/bot", at(41, 0))
    };
    let own_referrer = RawEvent {
        referrer_host: "bing.com".into(),
        referrer_source: "Bing".into(),
        ..browser(ids, None, "/b", at(45, 0))
    };
    vec![
        google_entry,
        custom_keep,
        browser(ids, Some(7001), "/a", at(35, 0)),
        browser(ids, Some(7002), "/a", at(40, 30)),
        bot,
        raw_event_at(ids, None, "pageview", "/server", at(42, 0)),
        own_referrer,
        browser(ids, Some(7002), "/in-gap", at(50, 10)),
        browser(
            ids,
            Some(7002),
            "/after",
            Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 1).unwrap(),
        ),
    ]
}

pub(super) async fn write_checkpoint(stream: &str, processed_until: DateTime<Utc>) {
    let settings = metrilark_core::config::Settings::load().expect("settings");
    let writer = metrilark_storage::clickhouse::client(&settings.clickhouse)
        .expect("ClickHouse writer client from METRILARK__CLICKHOUSE__*");
    let instant = processed_until.format("%Y-%m-%d %H:%M:%S%.6f").to_string();
    writer
        .query(CHECKPOINT_INSERT)
        .param("dataset", Uuid::new_v4())
        .param("activation", Uuid::new_v4())
        .param("stream", stream)
        .param("kind", "bootstrap_bottom")
        .param("processed_until", instant.as_str())
        .param("utc", "UTC")
        .execute()
        .await
        .expect("ingest_checkpoint insert must succeed against the CI ClickHouse");
}

fn seed_gap(fixture: &Fixture) {
    let (_, project, environment) = fixture_ids(fixture);
    psql_scalar(
        &format!(
            "INSERT INTO public.data_gaps (project_id, environment_id, from_ts, to_ts, reason) \
             VALUES ('{project}', '{environment}', '2026-11-11T09:50:00Z', '2026-11-11T09:52:00Z', 'journal_new_epoch')"
        ),
        "postgres",
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live ClickHouse"]
async fn realtime_against_live_clickhouse() {
    let (mut app, live) = app_with_optional_live_ch();
    assert!(
        live,
        "live CH required: METRILARK__CLICKHOUSE_QUERY__* must point at compose query_ro"
    );
    // An own checkpoint stream: the watermark of this test only.
    app.checkpoint_stream = format!("realtime-test-{}", Uuid::new_v4());
    let stream = app.checkpoint_stream.clone();
    let client = app.query_ch.clone().expect("live query client");
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    set_clock(Some(now()));

    // Before the first checkpoint: an empty window at the minute of now.
    let (status, body) = realtime(&router, &fixture, "environment=production").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["window"],
        json!({"from": "2026-11-11T10:01:00Z", "to": "2026-11-11T10:01:00Z"})
    );
    assert_eq!(body["minutes"], json!([]));

    write_raw(&window_rows(&fixture)).await;
    write_checkpoint(&stream, now() - Duration::seconds(31)).await;
    seed_gap(&fixture);

    let started = Instant::now();
    let (status, body) = realtime(&router, &fixture, "environment=production").await;
    let elapsed = started.elapsed().as_millis();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        elapsed < SHORT_CLASS_TARGET_MS,
        "realtime took {elapsed} ms"
    );
    assert_eq!(body["version"], 1);
    assert_eq!(body["scope"]["environment"], "production");
    assert_eq!(body["scope"]["project_id"], fixture.project.as_str());
    assert_eq!(
        body["window"],
        json!({"from": "2026-11-11T09:30:00Z", "to": "2026-11-11T10:00:00Z"})
    );
    let minutes = body["minutes"].as_array().expect("minutes");
    assert_eq!(minutes.len(), 30);
    let counted: Vec<(String, Value)> = minutes
        .iter()
        .filter(|m| m["pageviews"] != 0)
        .map(|m| {
            (
                m["minute"].as_str().expect("minute").to_owned(),
                m["pageviews"].clone(),
            )
        })
        .collect();
    let minute = |m: u32| format!("2026-11-11T09:{m:02}:00Z");
    assert_eq!(
        counted,
        vec![
            (minute(35), json!(1)),
            (minute(40), json!(1)),
            (minute(45), json!(1)),
            (minute(50), Value::Null),
            (minute(51), Value::Null),
        ],
        "{body}"
    );
    // The visit begun before the window keeps its source; an event without a
    // visitor has its own; the event in the gapped minute counts nowhere.
    assert_eq!(
        body["pages"],
        json!([{"path": "/a", "pageviews": 2}, {"path": "/b", "pageviews": 1}])
    );
    assert_eq!(
        body["sources"],
        json!([
            {"referrer_source": "Bing", "pageviews": 1},
            {"referrer_source": "Google", "pageviews": 1},
            {"referrer_source": null, "pageviews": 1},
        ])
    );
    let gaps = body["data_gaps"].as_array().expect("data_gaps");
    assert_eq!(gaps.len(), 1, "{body}");
    assert_eq!(gaps[0]["reason"], "journal_new_epoch");

    // Staging reads its own table: nothing there.
    let (status, body) = realtime(&router, &fixture, "environment=staging").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pages"], json!([]));
    assert_eq!(body["sources"], json!([]));

    overflow_is_refused_by_clickhouse(&client, &fixture).await;
    set_clock(None);
}

/// M1: past its row cap ClickHouse throws instead of truncating, and the
/// report maps that to 503 — the same reads with a cap below this window.
async fn overflow_is_refused_by_clickhouse(
    client: &metrilark_storage::clickhouse::AnalyticsHttp,
    fixture: &Fixture,
) {
    use metrilark_storage::report_ch::{RawTable, ReportEnvironment};
    use metrilark_storage::report_ch_realtime::{
        RealtimeLimits, RealtimeScope, RealtimeSpan, load_visitor_days, load_window_pageviews,
    };
    let (_, project, environment) = fixture_ids(fixture);
    let scope = RealtimeScope {
        project,
        environment: ReportEnvironment {
            id: environment,
            raw: RawTable::Production,
        },
        generation: 1,
    };
    let span = RealtimeSpan {
        start: at(30, 0),
        end: at(30, 0) + Duration::minutes(30),
        first_day: at(30, 0).date_naive().pred_opt().expect("day"),
        last_day: at(30, 0).date_naive().succ_opt().expect("day"),
    };
    let tight = RealtimeLimits {
        max_rows: 1,
        ..RealtimeLimits::DEFAULT
    };
    let roomy = load_window_pageviews(client, scope, span, RealtimeLimits::DEFAULT)
        .await
        .expect("within the default caps");
    assert!(roomy.len() > 1, "the window holds more than the tight cap");
    let window = load_window_pageviews(client, scope, span, tight)
        .await
        .expect_err("more rows than the cap");
    assert_eq!(window.cause, "clickhouse.too_many_rows_or_bytes");
    let visitors = load_visitor_days(client, scope, span, span.end, tight)
        .await
        .expect_err("more visitors than the cap");
    assert!(visitors.cause.starts_with("clickhouse."), "{visitors:?}");
    let response = axum::response::IntoResponse::into_response(
        crate::reports::realtime::read_failed(scope, "window", &window),
    );
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(response.headers().contains_key("retry-after"));
}
