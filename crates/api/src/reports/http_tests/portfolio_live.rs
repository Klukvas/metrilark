//! Live reads of `getPortfolioReport` (review m4, M1): another
//! organization's rows in the same tables never reach the portfolio,
//! staging and production stay apart, the raw days counted in ClickHouse
//! fold exactly as F over the same rows, and caps and the raw budget refuse
//! instead of truncating.

use super::Fixture;
use super::foreign_tz_goal::build_day;
use super::overview_goal::{fixture_ids, raw_event_at, write_raw};
use super::portfolio::{metric, now, portfolio, seed_project, utc};
use super::psql_scalar;
use crate::dto;
use axum::http::StatusCode;
use chrono::{NaiveDate, Utc};
use metrilark_processing::mapping::{BillClass, DeviceType, RawEvent, RawTarget};
use metrilark_processing::write::AnalyticsWriter;
use metrilark_query::portfolio::{GoalValueCounts, day_fold_of_counts, day_fold_of_events};
use metrilark_query::{GoalSpec, goal_dim_key, set_clock};
use metrilark_storage::clickhouse::AnalyticsHttp;
use metrilark_storage::report_ch::{RawTable, ReportEnvironment, load_raw_events};
use metrilark_storage::report_ch_portfolio::{PortfolioLimits, PortfolioScope};
use metrilark_storage::report_ch_portfolio_raw::{
    PortfolioRawDay, PortfolioRawError, RawGoalKey, load_portfolio_raw,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

fn nov(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, day).expect("date")
}

/// `(organization, project, production environment)` of the foreign
/// organization's project.
type Ids = (Uuid, Uuid, Uuid);

/// A day of every kind of row F tells apart: browser pageviews and events
/// with and without a visitor, a bot, a diagnostic event, server events.
fn mixed_day(ids: Ids) -> Vec<RawEvent> {
    let at = |minute: u32| utc(&format!("2026-11-11T08:{minute:02}:00Z"));
    let mut bot = raw_event_at(ids, Some(9), "pageview", "/a", at(5));
    bot.device_type = DeviceType::Bot;
    let mut diagnostic = raw_event_at(ids, Some(9), "pageview", "/a", at(6));
    diagnostic.bill_class = BillClass::Diagnostic;
    vec![
        raw_event_at(ids, Some(7), "pageview", "/a", at(1)),
        raw_event_at(ids, Some(7), "pageview", "/a", at(2)),
        raw_event_at(ids, Some(8), "signup", "/a", at(3)),
        raw_event_at(ids, Some(8), "pageview", "/b", at(4)),
        bot,
        diagnostic,
        raw_event_at(ids, None, "paid", "/a", at(7)),
        raw_event_at(ids, None, "signup", "", at(8)),
    ]
}

/// A project of the foreign organization with raw rows on 10 and 11
/// November and aggregates built for 10 November; its ids.
pub(super) async fn seed_foreign_rows(fixture: &Fixture) -> Ids {
    let org = dto::parse_id("org", &fixture.foreign_org).expect("org");
    let (project, environment) = seed_project(org, "Foreign", "Etc/UTC", "active");
    let ids = (org, project, environment);
    let mut rows = mixed_day(ids);
    rows.push(raw_event_at(
        ids,
        Some(10),
        "pageview",
        "/",
        utc("2026-11-10T08:00:00Z"),
    ));
    write_raw(&rows).await;
    build_day(project, environment, nov(10)).await;
    ids
}

/// Home: a built 10 November (one pageview) besides the raw 11 November.
/// The foreign organization's raw and aggregate rows of the same days, in
/// the same tables, change nothing.
pub(super) async fn foreign_rows_never_reach_the_portfolio(
    router: &axum::Router,
    fixture: &Fixture,
    foreign: Ids,
) {
    let home = fixture_ids(fixture);
    write_raw(&[raw_event_at(
        home,
        Some(6),
        "pageview",
        "/",
        utc("2026-11-10T08:00:00Z"),
    )])
    .await;
    build_day(home.1, home.2, nov(10)).await;
    let two_days = "environment=production&from=2026-11-10&to=2026-11-11";
    let (status, body) = portfolio(router, fixture, two_days).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let projects = body["projects"].as_array().expect("projects");
    let foreign_id = dto::typeid("prj", foreign.1);
    assert!(
        projects
            .iter()
            .all(|p| p["project_id"] != foreign_id.as_str())
    );
    assert_eq!(
        metric(&projects[0]["metrics"], "pageviews")["value"],
        3,
        "{body}"
    );
    let totals = &body["totals"]["metrics"];
    assert_eq!(metric(totals, "pageviews")["value"], 4, "{body}");
    assert_eq!(metric(totals, "visitors")["value"], 4, "{body}");
    assert_eq!(metric(totals, "events")["value"], 0, "{body}");
    assert_eq!(metric(totals, "server_events")["value"], 0, "{body}");
}

async fn write_staging(rows: &[RawEvent]) {
    let settings = metrilark_core::config::Settings::load().expect("settings");
    let writer = metrilark_storage::clickhouse::client(&settings.clickhouse)
        .expect("ClickHouse writer client from METRILARK__CLICKHOUSE__*");
    AnalyticsWriter::new(writer)
        .insert_raw(RawTarget::Staging.table(), rows)
        .await
        .expect("events_raw_staging insert must succeed against the CI ClickHouse");
}

/// A staging request reads only staging rows, a production one only
/// production rows. On the real date: `events_raw_staging` keeps 7 days
/// (TTL on `analytic_date`), so a row of the fixture's November is dropped
/// on insert.
pub(super) async fn staging_and_production_stay_apart(router: &axum::Router, fixture: &Fixture) {
    let (org, project, production) = fixture_ids(fixture);
    let staging = Uuid::parse_str(&psql_scalar(
        &format!(
            "SELECT id FROM public.environment WHERE project_id='{project}' AND kind='staging'"
        ),
        "postgres",
    ))
    .expect("staging environment");
    let real_now = Utc::now();
    let today = real_now.date_naive();
    let at = today.and_hms_opt(0, 0, 1).expect("time").and_utc();
    assert!(at < real_now, "not in the first second of a UTC day");
    write_staging(&[raw_event_at(
        (org, project, staging),
        Some(11),
        "pageview",
        "/",
        at,
    )])
    .await;
    write_raw(&[
        raw_event_at((org, project, production), Some(12), "pageview", "/", at),
        raw_event_at((org, project, production), Some(13), "pageview", "/", at),
    ])
    .await;
    set_clock(Some(real_now));
    let day = format!("from={today}&to={today}");
    for (environment, home) in [("staging", 1), ("production", 2)] {
        let query = format!("environment={environment}&{day}");
        let (status, body) = portfolio(router, fixture, &query).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["environment"], environment, "{body}");
        let projects = body["projects"].as_array().expect("projects");
        assert_eq!(
            projects[0]["project_id"],
            dto::typeid("prj", project).as_str()
        );
        assert_eq!(
            metric(&projects[0]["metrics"], "pageviews")["value"],
            home,
            "{body}"
        );
        assert_eq!(
            metric(&body["totals"]["metrics"], "pageviews")["value"],
            home,
            "{body}"
        );
    }
    set_clock(Some(now()));
}

fn scope(ids: Ids) -> PortfolioScope {
    PortfolioScope {
        project: ids.1,
        environment: ids.2,
        generation: 1,
    }
}

fn spec(matcher: Value) -> GoalSpec {
    GoalSpec {
        goal_id: "goal_live".into(),
        name: String::new(),
        key: goal_dim_key(&matcher).expect("goal"),
    }
}

/// Decision S7-11: for every goal kind, the counts of the two templates
/// fold to what F builds from the same `events_raw FINAL` rows.
pub(super) async fn clickhouse_counts_fold_like_f(client: &AnalyticsHttp, foreign: Ids) {
    let environment = ReportEnvironment {
        id: foreign.2,
        raw: RawTable::Production,
    };
    let events = load_raw_events(
        client,
        foreign.1,
        environment,
        1,
        nov(11),
        &BTreeSet::new(),
        Some(now()),
    )
    .await
    .expect("raw day");
    assert_eq!(events.len(), 8, "the mixed day");
    for matcher in [
        json!({"type": "pageview", "path": "/a"}),
        json!({"type": "pageview", "path": "/b"}),
        json!({"type": "event", "name": "signup"}),
        json!({"type": "event", "name": "signup", "source_class": "trusted_server"}),
        json!({"type": "event", "name": "paid", "source_class": "trusted_server"}),
    ] {
        let goal = spec(matcher);
        let day = PortfolioRawDay {
            scope: scope(foreign),
            date: nov(11),
            cut: now(),
            goal: Some(RawGoalKey {
                dimension: goal.key.dimension,
                value: goal.key.value.clone(),
            }),
        };
        let counted = load_portfolio_raw(
            client,
            RawTable::Production,
            &[day],
            PortfolioLimits::DEFAULT,
        )
        .await
        .expect("within the budget");
        let counts = counted[&foreign.1][&nov(11)];
        let goal_counts = counts.goal.map(|g| GoalValueCounts {
            value_events: g.value_events,
            ranked_before: g.ranked_before,
            browser_pageviews: g.browser_pageviews,
            browser_events: g.browser_events,
            server_events: g.server_events,
            visitor_days: g.visitor_days,
            pageview_visitor_days: g.pageview_visitor_days,
        });
        let by_counts = day_fold_of_counts(nov(11), counts.totals, goal_counts.map(|c| (&goal, c)));
        let by_f = day_fold_of_events(&events, Some(&goal), now());
        let shown = |fold: &metrilark_query::portfolio::DayFold| {
            let t = fold.totals;
            (
                t.visitors,
                t.pageviews,
                t.events,
                t.server_events,
                fold.goal_cells.clone(),
            )
        };
        assert_eq!(shown(&by_counts), shown(&by_f), "{:?}", goal.key);
    }
}

/// Past a read's row cap ClickHouse throws instead of truncating; past
/// the portfolio's raw budget the reads stop.
pub(super) async fn caps_and_budget_refuse(client: &AnalyticsHttp, foreign: Ids) {
    let days: Vec<PortfolioRawDay> = [nov(10), nov(11)]
        .into_iter()
        .map(|date| PortfolioRawDay {
            scope: scope(foreign),
            date,
            cut: now(),
            goal: None,
        })
        .collect();
    let roomy = load_portfolio_raw(
        client,
        RawTable::Production,
        &days,
        PortfolioLimits::DEFAULT,
    )
    .await
    .expect("within the default caps");
    assert_eq!(roomy[&foreign.1].len(), 2);
    let tight = PortfolioLimits {
        max_rows: 1,
        ..PortfolioLimits::DEFAULT
    };
    match load_portfolio_raw(client, RawTable::Production, &days, tight).await {
        // Two days are two keys: the key set is over `max_rows_in_set`
        // before any row is read.
        Err(PortfolioRawError::Read { read, error }) => {
            assert_eq!(read, "raw_totals");
            assert_eq!(error.cause, "clickhouse.set_size_limit_exceeded");
        }
        other => panic!("over the cap is an error, not a short answer: {other:?}"),
    }
    let spent = PortfolioLimits {
        max_raw_rows: 1,
        ..PortfolioLimits::DEFAULT
    };
    assert_eq!(
        load_portfolio_raw(client, RawTable::Production, &days, spent).await,
        Err(PortfolioRawError::OverBudget {
            reason: "raw_rows_over_budget"
        })
    );
}
