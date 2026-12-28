//! Narrow library harness: golden 3-09 overview/breakdown/goals/funnel inputs →
//! shared F (`metrilark-metrics`) + report assembly (`assemble_*`), no HTTP / CH.
//!
//! Full HTTP e2e golden remains ticket 3-07. Goal fixtures 26/36 (and the
//! overview with `goal_id` of 10/39/47, and every overview of 04 in the
//! project and a foreign timezone) are driven from the fixture JSON in
//! `golden_goals`, funnel fixtures 11/18/25 in `golden_funnel`; case 26 below
//! keeps the explicit path-case checks.

use crate::breakdown::{DayDimRows, DimTotals, assemble_breakdown, fold_breakdown};
use crate::compare::CompareMode;
use crate::goals::{
    GoalDimCell, GoalDimKey, VisitorsSide, assemble_goal_row, fold_goal_side, goal_dim_key,
};
use crate::overview::{SideTotals, assemble_metrics};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use metrilark_metrics::{
    BillClass, DayTotals, DeviceType, RawEvent, SourceClass, SourceCursor, build_day,
};
use serde_json::Value;

pub(crate) fn raw(
    visitor: Option<u64>,
    name: &str,
    accepted: DateTime<Utc>,
    occurred: DateTime<Utc>,
    path: &str,
    event_id: &str,
) -> RawEvent {
    RawEvent {
        organization_id: Default::default(),
        project_id: Default::default(),
        environment_id: Default::default(),
        generation: 1,
        source_class: SourceClass::PublicBrowser,
        event_id: event_id.into(),
        accepted_at: accepted,
        analytic_date: accepted.date_naive(),
        project_tz: "Europe/Kyiv".into(),
        batch_index: 0,
        journal_txid: 1,
        journal_seq: 1,
        ver: 1,
        mapping_v: 1,
        schema_version: 1,
        cleaner_version: 1,
        config_version: 1,
        visitor_id: visitor,
        name: name.into(),
        occurred_at: occurred,
        t_raw: occurred,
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
        browser: "Safari".into(),
        os: "macOS".into(),
        browser_major: 18,
        os_major: 14,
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

fn source() -> SourceCursor {
    SourceCursor {
        epoch: 1,
        txid: 1,
        seq: 1,
    }
}

fn metric_value(metrics: &[Value], key: &str) -> Value {
    metrics
        .iter()
        .find(|m| m["key"] == key)
        .cloned()
        .unwrap_or_else(|| panic!("missing assembled metric {key}"))
}

fn golden_metric(report: &Value, key: &str) -> Value {
    report["response"]["data"]["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .find(|m| m["key"] == key)
        .cloned()
        .unwrap_or_else(|| panic!("missing golden metric {key}"))
}

/// Cases that need live ClickHouse / HTTP (or huge synthetic tails) — not this harness.
pub const GOLDEN_NEED_CH_OR_E2E: &[&str] = &[
    "33-breakdown-other", // 1000+ prop variants / daily tail
    "46-daily-tail-search-filter",
    "51-daily-tail-raw-retention",
    "52-daily-top-k-before-until",
    "53-daily-tail-until-raw-retention",
    "54-folded-visit-attribution-until",
    // 11/18/25 funnel: fixture-driven in `golden_funnel` (S4 engine).
    // Partial — `golden_goals` drives getGoalsReport (36) and
    // getOverviewReport with goal_id (26), `golden_breakdown_goal` the
    // breakdowns with goal_id (26 reports 3–6, 3-10 S4) through our code;
    // what remains is the HTTP e2e golden of all three (3-07).
    "26-goal-matching",
    // Partial — as 26; its series with goal_id (reports 3–4) run in
    // `golden_timeseries` (3-10 S3).
    "36-goals-report",
    // Partial — `golden_timeseries` drives their series (3-10 S1–S2). Left:
    // overviews over the timezone history, which no harness drives yet — 40
    // reports 0–3, 5–7, 41 reports 0–1. 34, 35 and 49 are wholly there.
    "40-timezone-rollback",
    "41-timezone-floor-history",
    // Partial — `golden_goals` drives the overview with goal_id without a
    // filter (report 0), `golden_filters` the 16 filtered ones (3-10 S9).
    // Left: the filtered funnel, goals, series and breakdowns (e2e-golden).
    "39-filter-levels",
    // Partial — `golden_timeseries` drives hourly reports 0–4 (4: the
    // conversion with goal_id), `golden_goals` the daily overview with
    // goal_id (5). Left: filtered reports 6–9 (e2e-golden, 3-10 S9).
    "47-hour-visits-conversion",
    // Partial — `golden_timeseries` drives every series (3-10 S2). Left: the
    // compared overviews 1, 3, 5, 7, 9, which no harness drives yet.
    "48-hour-dst-compare",
    // 38 and 50 (realtime) are wholly in `golden_realtime` (3-10 S6); the
    // envelope (`scope`, `generated_at`) is compared by e2e-golden. 37
    // (portfolio) is wholly in `golden_portfolio` (3-10 S7).
];

#[test]
fn golden_01_overview_via_f_and_assemble_metrics() {
    let golden: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/fixtures/golden/01-basic-counters.json"
    ))
    .expect("golden 01");
    let report = &golden["expected"]["reports"][0];
    assert_eq!(report["request"]["operation"], "getOverviewReport");

    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let events = vec![
        raw(
            Some(1),
            "pageview",
            t0,
            t0 - Duration::seconds(2),
            "/",
            "e1",
        ),
        raw(
            Some(1),
            "pageview",
            t0 + Duration::minutes(2),
            t0 + Duration::minutes(2) - Duration::seconds(2),
            "/pricing",
            "e2",
        ),
        raw(
            Some(1),
            "pageview",
            t0 + Duration::minutes(4),
            t0 + Duration::minutes(4) - Duration::seconds(2),
            "/docs",
            "e3",
        ),
    ];
    let day = build_day(&events, source(), t0);
    let totals = DayTotals::from_agg_day(day.agg_day.as_ref().expect("agg_day"));
    let side = SideTotals {
        totals,
        unavailable: false,
    };
    let assembled = assemble_metrics(side, None, CompareMode::None, false, true);

    for key in ["visitors", "visits", "pageviews", "events"] {
        let got = metric_value(&assembled, key);
        let want = golden_metric(report, key);
        assert_eq!(got["value"], want["value"], "overview metric {key}");
    }
    let got_dur = metric_value(&assembled, "visit_duration");
    let want_dur = golden_metric(report, "visit_duration");
    assert_eq!(
        got_dur["value"]
            .as_f64()
            .or_else(|| got_dur["value"].as_u64().map(|u| u as f64)),
        want_dur["value"]
            .as_f64()
            .or_else(|| want_dur["value"].as_u64().map(|u| u as f64)),
        "overview metric visit_duration"
    );
}

#[test]
fn golden_01_path_breakdown_via_f_and_assemble_breakdown() {
    // Overview case has no breakdown report; use F path dims and assert fold
    // identity matches the three pageview paths from inputs.
    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let events = vec![
        raw(Some(1), "pageview", t0, t0, "/", "e1"),
        raw(
            Some(1),
            "pageview",
            t0 + Duration::minutes(2),
            t0 + Duration::minutes(2),
            "/pricing",
            "e2",
        ),
        raw(
            Some(1),
            "pageview",
            t0 + Duration::minutes(4),
            t0 + Duration::minutes(4),
            "/docs",
            "e3",
        ),
    ];
    let day = build_day(&events, source(), t0);
    let mut rows = DayDimRows::default();
    for cell in day.agg_dim.iter().filter(|r| r.dimension == "path") {
        rows.push(cell.value.clone(), DimTotals::from(cell));
    }
    let fold = fold_breakdown(&[rows], 10, None);
    let breakdown = assemble_breakdown(
        "path",
        10,
        &fold,
        None,
        CompareMode::None,
        false,
        true,
        false,
        false,
    );
    let got_rows = breakdown["rows"].as_array().expect("rows");
    assert_eq!(got_rows.len(), 3, "{breakdown}");
    let paths: Vec<_> = got_rows
        .iter()
        .map(|r| r["value"].as_str().unwrap_or_default())
        .collect();
    assert!(paths.contains(&"/"));
    assert!(paths.contains(&"/pricing"));
    assert!(paths.contains(&"/docs"));
    // Tie-break by value: each path has pageviews=1 from F.
    for row in got_rows {
        let pv = row["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["key"] == "pageviews")
            .expect("pv");
        assert_eq!(pv["value"], 1);
    }
}

#[test]
fn golden_harness_lists_ch_bound_cases() {
    // Keeps the exclusion list intentional for the S6 report.
    assert!(GOLDEN_NEED_CH_OR_E2E.contains(&"33-breakdown-other"));
    assert!(!GOLDEN_NEED_CH_OR_E2E.contains(&"18-funnel-window"));
    assert!(!GOLDEN_NEED_CH_OR_E2E.contains(&"11-funnel-order"));
    assert!(!GOLDEN_NEED_CH_OR_E2E.contains(&"25-repeated-funnel-steps"));
    assert!(!GOLDEN_NEED_CH_OR_E2E.contains(&"38-realtime-window"));
    assert!(!GOLDEN_NEED_CH_OR_E2E.contains(&"50-realtime-data-gaps"));
    assert!(!GOLDEN_NEED_CH_OR_E2E.contains(&"37-portfolio-timezones"));
    // Partial entries: the library part runs in `golden_goals`.
    assert!(GOLDEN_NEED_CH_OR_E2E.contains(&"36-goals-report"));
    assert!(GOLDEN_NEED_CH_OR_E2E.contains(&"26-goal-matching"));
}

pub(crate) fn raw_server(name: &str, accepted: DateTime<Utc>, event_id: &str) -> RawEvent {
    let mut e = raw(None, name, accepted, accepted, "/", event_id);
    e.source_class = SourceClass::TrustedServer;
    e
}

#[test]
fn golden_26_goal_matching_via_f_and_assemble() {
    // Case 26 why: /Done×2 (v1) + /done×1 (v2); signup×2 browser (v1); signup×2 server.
    // Page goal /Done → events 2, conversion 1/2; browser signup → 2, 1/2;
    // server signup → 2, null/no_visitor_identity. Path case-sensitive.
    let golden: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/fixtures/golden/26-goal-matching.json"
    ))
    .expect("golden 26");
    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let events = vec![
        raw(Some(1), "pageview", t0, t0, "/Done", "e1"),
        raw(
            Some(1),
            "pageview",
            t0 + Duration::minutes(1),
            t0 + Duration::minutes(1),
            "/Done",
            "e2",
        ),
        raw(
            Some(2),
            "pageview",
            t0 + Duration::minutes(2),
            t0 + Duration::minutes(2),
            "/done",
            "e3",
        ),
        raw(
            Some(1),
            "signup",
            t0 + Duration::minutes(3),
            t0 + Duration::minutes(3),
            "/",
            "e4",
        ),
        raw(
            Some(1),
            "signup",
            t0 + Duration::minutes(4),
            t0 + Duration::minutes(4),
            "/",
            "e5",
        ),
        raw_server("signup", t0 + Duration::minutes(5), "e6"),
        raw_server("signup", t0 + Duration::minutes(6), "e7"),
    ];
    let day = build_day(&events, source(), t0);
    let totals = DayTotals::from_agg_day(day.agg_day.as_ref().expect("agg_day"));
    assert_eq!(totals.visitors, 2);
    let day_date = NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
    let cells: Vec<GoalDimCell> = day
        .agg_dim
        .iter()
        .filter(|r| r.dimension == "path" || r.dimension == "name")
        .map(|r| GoalDimCell {
            analytic_date: day_date,
            source_class: r.source_class.as_str().to_string(),
            value: r.value.clone(),
            events: r.events,
            pageviews: r.pageviews,
            visitor_days: r.visitor_days,
            pageview_visitor_days: r.pageview_visitor_days,
        })
        .collect();

    let goals = golden["project"]["goals"].as_array().expect("goals");
    let visitors = VisitorsSide {
        visitors: totals.visitors,
        unavailable: false,
    };
    let expected_overview = &golden["expected"]["reports"];
    for (i, goal) in goals.iter().enumerate() {
        let key = goal_dim_key(&goal["match"]).expect("match");
        let side = fold_goal_side(&cells, &key, &[day_date], false);
        let row = assemble_goal_row(
            goal["id"].as_str().unwrap(),
            goal["name"].as_str().unwrap(),
            key.source_class,
            key.trusted_server,
            side,
            None,
            visitors,
            None,
            CompareMode::None,
            false,
            true,
        );
        // Overview-with-goal_id reports carry conversion_rate + goal_events at end.
        let report = &expected_overview[i]["response"]["data"]["metrics"];
        let want_events = report
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["key"] == "goal_events")
            .expect("goal_events");
        let want_conv = report
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["key"] == "conversion_rate")
            .expect("conversion_rate");
        assert_eq!(
            row["metrics"][0]["value"], want_events["value"],
            "goal {} events",
            goal["id"]
        );
        assert_eq!(
            row["metrics"][1]["value"], want_conv["value"],
            "goal {} conversion value",
            goal["id"]
        );
        if want_conv["value"].is_null() {
            assert_eq!(
                row["metrics"][1]["reason"], want_conv["reason"],
                "goal {} conversion reason",
                goal["id"]
            );
        } else {
            assert_eq!(row["metrics"][1]["numerator"], want_conv["numerator"]);
            assert_eq!(row["metrics"][1]["denominator"], want_conv["denominator"]);
        }
    }

    // Case sensitivity: /done must not match /Done page goal.
    let done_key = GoalDimKey {
        dimension: "path",
        value: "/Done".into(),
        source_class: "public_browser",
        pageview: true,
        trusted_server: false,
    };
    let lower = GoalDimKey {
        value: "/done".into(),
        ..done_key.clone()
    };
    assert_eq!(
        fold_goal_side(&cells, &done_key, &[day_date], false).goal_events,
        2
    );
    assert_eq!(
        fold_goal_side(&cells, &lower, &[day_date], false).goal_events,
        1
    );
}
