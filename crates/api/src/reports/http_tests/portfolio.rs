//! 3-10 S7: `getPortfolioReport` (metrics.md «Портфель», консилиум Q6).
//!
//! Without ClickHouse: 403/422 first (`filter` is 422 before any read),
//! 503 `reports_restoring` under a restore pause, then 503
//! `temporarily_unavailable` for the whole portfolio. Live: the fixture's
//! UTC project and a Kiritimati project (UTC+14, a day ahead) of the same
//! organization, each read in its own zone; a project in `deleting.fenced`
//! is not in the portfolio; the reads of [`super::portfolio_live`].

use super::overview_goal::{fixture_ids, raw_event_at, write_raw};
use super::portfolio_live;
use super::realtime::write_checkpoint;
use super::{
    Fixture, app, app_with_optional_live_ch, assert_field, json_response, psql_scalar, seed,
};
use crate::{dto, http};
use axum::http::{Method, StatusCode};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use metrilark_processing::mapping::{RawEvent, SourceClass};
use metrilark_query::set_clock;
use serde_json::Value;
use uuid::Uuid;

/// 10:01:15 UTC on 11 November: already 12 November in Kiritimati.
pub(super) fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 10, 1, 15).unwrap()
}

fn portfolio_path(org: &str, query: &str) -> String {
    format!("/api/v1/orgs/{org}/reports/portfolio?{query}")
}

pub(super) async fn portfolio(
    router: &axum::Router,
    fixture: &Fixture,
    query: &str,
) -> (StatusCode, Value) {
    let path = portfolio_path(&fixture.home_org, query);
    let (status, body, _) = json_response(router, Method::GET, &path, &fixture.viewer).await;
    (status, body)
}

async fn assert_503(router: &axum::Router, fixture: &Fixture, query: &str, code: &str) {
    let path = portfolio_path(&fixture.home_org, query);
    let (status, body, retry) = json_response(router, Method::GET, &path, &fixture.viewer).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{query}: {body}");
    assert_eq!(body["code"], code, "{query}: {body}");
    assert!(retry.is_some(), "{query}: 503 carries Retry-After");
}

const DAY: &str = "environment=production&from=2026-11-11&to=2026-11-11";

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn portfolio_refusals_and_restoring_come_before_clickhouse() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    set_clock(Some(now()));

    let foreign = portfolio_path(&fixture.foreign_org, DAY);
    let (status, body, _) = json_response(&router, Method::GET, &foreign, &fixture.viewer).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "not_member", "{body}");
    // The one contract text of an error (consilium Q7, G2-F2).
    assert_eq!(body["message"], "Нет доступа к этой организации.", "{body}");

    for (query, path, code) in [
        // No FilterQuery on the portfolio (OpenAPI «Фильтров нет»).
        (
            "from=2026-11-01&filter=path%3Ais%3A%2F",
            "query.filter",
            "not_allowed",
        ),
        (
            "from=2026-11-01&to=2026-11-02",
            "query.environment",
            "required",
        ),
        (
            "environment=production&to=2026-11-02",
            "query.from",
            "required",
        ),
        (
            "environment=production&from=2026-11-01",
            "query.to",
            "required",
        ),
        (
            "environment=production&from=2026-11-03&to=2026-11-02",
            "query.from",
            "from_after_to",
        ),
        // The only project is in UTC: 12 November is its tomorrow (Q6).
        (
            "environment=production&from=2026-11-12&to=2026-11-12",
            "query.from",
            "period_in_future",
        ),
    ] {
        let (status, body) = portfolio(&router, &fixture, query).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {body}");
        assert_field(&body, path, code);
    }

    psql_scalar(
        "INSERT INTO public.maintenance_pause (job, reason, actor) VALUES ('reports', '3-10 S7 http test', 'test')",
        "postgres",
    );
    let (status, body) = portfolio(&router, &fixture, DAY).await;
    let filtered = format!("{DAY}&filter=path%3Ais%3A%2F");
    let (filter_status, filter_body) = portfolio(&router, &fixture, &filtered).await;
    psql_scalar(
        "DELETE FROM public.maintenance_pause WHERE job = 'reports'",
        "postgres",
    );
    // The filter is refused before the control-plane read that sees the pause.
    assert_eq!(
        filter_status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{filter_body}"
    );
    assert_field(&filter_body, "query.filter", "not_allowed");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "reports_restoring", "{body}");

    // No ClickHouse: the whole portfolio is unavailable, no partial list.
    assert_503(&router, &fixture, DAY, "temporarily_unavailable").await;
    set_clock(None);
}

/// A project of `org` in `zone` and `state`, with both environments as
/// `createProject` makes them; returns its id and its production
/// environment.
pub(super) fn seed_project(org: Uuid, name: &str, zone: &str, state: &str) -> (Uuid, Uuid) {
    let ids = psql_scalar(
        &format!(
            "WITH p AS (INSERT INTO public.project (organization_id, name, timezone, lifecycle_state) \
             VALUES ('{org}', '{name}', '{zone}', '{state}') RETURNING id), \
             s AS (INSERT INTO public.project_settings (project_id) SELECT id FROM p), \
             e AS (INSERT INTO public.environment (project_id, kind, hostname_filter_enabled) \
             SELECT id, kind, kind = 'production' FROM p, \
             (VALUES ('production'), ('staging')) AS kinds(kind) RETURNING id, kind) \
             SELECT (SELECT id FROM p)::text || '|' || \
             (SELECT id FROM e WHERE kind = 'production')::text"
        ),
        "postgres",
    );
    let (project, environment) = ids.split_once('|').expect("project|environment");
    (
        Uuid::parse_str(project).expect("project"),
        Uuid::parse_str(environment).expect("environment"),
    )
}

fn home_org(fixture: &Fixture) -> Uuid {
    dto::parse_id("org", &fixture.home_org).expect("org")
}

/// A browser pageview of a project in `zone` on its local `date`.
pub(super) fn pageview_of(
    ids: (Uuid, Uuid, Uuid),
    zone: &str,
    date: NaiveDate,
    visitor: u64,
    at: DateTime<Utc>,
) -> RawEvent {
    RawEvent {
        source_class: SourceClass::PublicBrowser,
        analytic_date: date,
        project_tz: zone.into(),
        ..raw_event_at(ids, Some(visitor), "pageview", "/", at)
    }
}

pub(super) fn utc(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("instant")
        .with_timezone(&Utc)
}

pub(super) fn metric<'a>(metrics: &'a Value, key: &str) -> &'a Value {
    metrics
        .as_array()
        .expect("metrics")
        .iter()
        .find(|m| m["key"] == key)
        .unwrap_or_else(|| panic!("{key}: {metrics}"))
}

/// The flush of a test-only ingestion instance at `at`; removed on drop.
struct OutcomeFlush(String);

impl OutcomeFlush {
    fn at(at: DateTime<Utc>) -> Self {
        let instance = format!(
            "portfolio-test-{}",
            &Uuid::new_v4().simple().to_string()[..12]
        );
        psql_scalar(
            &format!(
                "INSERT INTO public.ingest_outcome_flush (instance_id, flushed_at) VALUES ('{instance}', '{}')",
                at.to_rfc3339()
            ),
            "postgres",
        );
        Self(instance)
    }
}

impl Drop for OutcomeFlush {
    fn drop(&mut self) {
        psql_scalar(
            &format!(
                "DELETE FROM public.ingest_outcome_flush WHERE instance_id = '{}'",
                self.0
            ),
            "postgres",
        );
    }
}

/// UTC: two visitors today before `now`, one after it. Kiritimati: its
/// 11 November (a closed past day there, read raw: no aggregates) and its
/// «today» 12 November.
async fn write_rows(fixture: &Fixture, east: (Uuid, Uuid)) {
    let home = fixture_ids(fixture);
    let east_ids = (home.0, east.0, east.1);
    let nov = |day| NaiveDate::from_ymd_opt(2026, 11, day).expect("date");
    write_raw(&[
        pageview_of(home, "Etc/UTC", nov(11), 1, utc("2026-11-11T09:00:00Z")),
        pageview_of(home, "Etc/UTC", nov(11), 2, utc("2026-11-11T09:30:00Z")),
        pageview_of(home, "Etc/UTC", nov(11), 3, now() + Duration::seconds(30)),
        pageview_of(
            east_ids,
            "Pacific/Kiritimati",
            nov(11),
            4,
            utc("2026-11-10T12:00:00Z"),
        ),
        pageview_of(
            east_ids,
            "Pacific/Kiritimati",
            nov(12),
            5,
            utc("2026-11-11T10:00:30Z"),
        ),
    ])
    .await;
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live ClickHouse"]
async fn portfolio_against_live_clickhouse() {
    let (mut app, live) = app_with_optional_live_ch();
    assert!(
        live,
        "live CH required: METRILARK__CLICKHOUSE_QUERY__* must point at compose query_ro"
    );
    app.checkpoint_stream = format!("portfolio-test-{}", Uuid::new_v4());
    let stream = app.checkpoint_stream.clone();
    let client = app.query_ch.clone().expect("live query client");
    let fixture = seed(&app);
    let east = seed_project(home_org(&fixture), "East", "Pacific/Kiritimati", "active");
    let (gone, _) = seed_project(home_org(&fixture), "Going", "Etc/UTC", "deleting.fenced");
    let (router, _) = http::router(app);
    set_clock(Some(now()));
    write_rows(&fixture, east).await;
    write_checkpoint(&stream, now() - Duration::seconds(31)).await;
    let _flush = OutcomeFlush::at(now() - Duration::seconds(10));

    let (status, body) = portfolio(&router, &fixture, DAY).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let projects = body["projects"].as_array().expect("projects");
    let ids: Vec<&str> = projects
        .iter()
        .map(|p| p["project_id"].as_str().expect("id"))
        .collect();
    let east_id = dto::typeid("prj", east.0);
    assert_eq!(
        ids,
        vec![fixture.project.as_str(), east_id.as_str()],
        "active projects in creation order; the deleting one is left out"
    );
    assert!(!ids.contains(&dto::typeid("prj", gone).as_str()));
    assert_eq!(projects[0]["timezone"], "Etc/UTC");
    assert_eq!(projects[1]["timezone"], "Pacific/Kiritimati");
    // UTC reads its today up to now; Kiritimati its whole 11 November.
    assert_eq!(
        metric(&projects[0]["metrics"], "pageviews")["value"],
        2,
        "{body}"
    );
    assert_eq!(
        metric(&projects[1]["metrics"], "pageviews")["value"],
        1,
        "{body}"
    );
    assert_eq!(projects[0]["collection"]["status"], "never_received");
    let visitors = metric(&body["totals"]["metrics"], "visitors");
    assert_eq!(visitors["value"], 3);
    assert_eq!(visitors["basis"], "project_daily_unique_sum");
    assert_eq!(body["period"]["is_current_interval_incomplete"], true);
    assert_eq!(body["freshness"]["processed_until"], "2026-11-11T10:00:44Z");

    // Q6: 12 November is in the future for UTC but today in Kiritimati.
    let tomorrow = "environment=production&from=2026-11-12&to=2026-11-12";
    let (status, body) = portfolio(&router, &fixture, tomorrow).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let projects = body["projects"].as_array().expect("projects");
    assert_eq!(metric(&projects[0]["metrics"], "pageviews")["value"], 0);
    assert_eq!(metric(&projects[1]["metrics"], "pageviews")["value"], 1);

    let foreign = portfolio_live::seed_foreign_rows(&fixture).await;
    portfolio_live::foreign_rows_never_reach_the_portfolio(&router, &fixture, foreign).await;
    portfolio_live::staging_and_production_stay_apart(&router, &fixture).await;
    portfolio_live::clickhouse_counts_fold_like_f(&client, foreign).await;
    portfolio_live::caps_and_budget_refuse(&client, foreign).await;
    set_clock(None);
}
