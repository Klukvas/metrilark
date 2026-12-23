//! Golden time series of 3-09 (3-10 S1), driven from the fixture JSON.
//!
//! Inputs → accepted events (`golden_inputs`, analytic dates by the
//! project's timezone history) → F per analytic day (`build_day`, the
//! worker's own fold; a day the side's end cuts is folded from the events
//! before the cut, as the handler reads it from raw). Everything else is
//! the handler's own `SeriesSetup`: the previous period, the sides' day
//! reads, the comparison or its `errors[]` block, the points, the gap list,
//! the `comparison` echo and freshness.
//!
//! Compared with the fixture: the whole `data` object (numbers as numbers,
//! instants as instants), `data_gaps`, `period.timezone`,
//! `is_current_interval_incomplete` and `freshness.is_complete`.
//!
//! Not produced here: `scope`, `version`, `metrics_v`, `processed_until`
//! (a ClickHouse checkpoint), and the routing of days between aggregates
//! and raw — no markers, so every fixture day goes through F, which is what
//! both give. Outside S1: `interval=hour` (S2), `goal_id` (S3) and `filter`
//! (refused with 503 until filters are applied, slice S9).

use crate::filter::ReportFilter;
use crate::gaps::{GapReason, data_gaps_json};
use crate::goal_rows::GoalSpec;
use crate::goals::GoalDimKey;
use crate::golden_goals::{
    as_numbers, gap_instants, goal_specs, merged_gaps, raw_event, report_tz_groups, reports,
};
use crate::golden_inputs::{input_events, project_history, timestamp};
use crate::overview::period_incomplete;
use crate::request::{ReportQuery, ReportRequest, validate_report_query};
use crate::timeseries::{
    BuiltSeries, DayFold, DayRead, DayWindow, GoalReadings, ProjectDays, SeriesGoals,
    SeriesInterval, SeriesPlan, SeriesSetup, SideKind, SideReadings, fold_filtered_raw_day,
    fold_raw_day, parse_metric, report_date_goals,
};
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use chrono_tz::Tz;
use metrilark_ingestion::time::TimezoneHistory;
use metrilark_metrics::RawEvent;
use serde_json::{Value, json};
use std::collections::BTreeMap;

type Gaps = Vec<(DateTime<Utc>, DateTime<Utc>, GapReason)>;

/// One environment of a fixture: accepted events by analytic date.
pub(crate) struct Fixture {
    history: TimezoneHistory,
    days: BTreeMap<NaiveDate, Vec<RawEvent>>,
    gaps: Gaps,
    first_analytic_date: Option<NaiveDate>,
    project_timezone: String,
    goals: Vec<GoalSpec>,
    /// `filter` of the series; empty folds every event, as without one.
    filter: ReportFilter,
}

pub(crate) fn fixture(golden: &Value, environment: &str) -> Fixture {
    let tz_name = golden["project"]["timezone"].as_str().expect("timezone");
    let tz: Tz = tz_name.parse().expect("project tz");
    let mut days: BTreeMap<NaiveDate, Vec<RawEvent>> = BTreeMap::new();
    for input in input_events(golden, tz)
        .iter()
        .filter(|input| input.environment == environment)
    {
        days.entry(input.analytic_date)
            .or_default()
            .push(raw_event(input, tz_name));
    }
    Fixture {
        history: project_history(golden),
        days,
        gaps: merged_gaps(golden, environment),
        first_analytic_date: golden["project"]["first_analytic_date"]
            .as_str()
            .map(|d| d.parse().expect("first_analytic_date")),
        project_timezone: tz_name.to_owned(),
        goals: if golden["project"]["goals"].is_array() {
            goal_specs(golden)
        } else {
            Vec::new()
        },
        filter: ReportFilter::default(),
    }
}

impl Fixture {
    /// The same fixture read through `filter`, as the handler reads a
    /// filtered series: every day from raw, through the report population.
    pub(crate) fn with_filter(self, filter: ReportFilter) -> Self {
        Self { filter, ..self }
    }

    /// F of the day's events before `cut`, as the handler folds a raw day,
    /// with the unique visitors of the day's windows.
    fn fold(
        &self,
        date: NaiveDate,
        cut: Option<DateTime<Utc>>,
        windows: &[DayWindow],
        goal: Option<&GoalDimKey>,
    ) -> DayFold {
        let events: Vec<RawEvent> = self
            .days
            .get(&date)
            .map(|events| {
                events
                    .iter()
                    .filter(|e| cut.is_none_or(|cut| e.accepted_at < cut))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if self.filter.is_empty() {
            return fold_raw_day(events, windows, goal);
        }
        fold_filtered_raw_day(&events, windows, goal, &self.filter)
    }

    /// Readings of one side from its planned day reads.
    fn readings(
        &self,
        setup: &SeriesSetup<'_>,
        plan: &SeriesPlan,
        kind: SideKind,
    ) -> (SideReadings, GoalReadings) {
        let side = plan.side(kind).expect("side is read");
        let windows = plan.fold_windows(kind);
        let goal = setup.fold_goal();
        let folds: BTreeMap<NaiveDate, DayFold> = side
            .reads
            .iter()
            .filter_map(|(date, read)| {
                let windows = windows.get(date).map_or(&[][..], Vec::as_slice);
                match read {
                    DayRead::Empty => None,
                    DayRead::Aggregates => Some((*date, self.fold(*date, None, windows, goal))),
                    DayRead::Raw { cut } => Some((*date, self.fold(*date, *cut, windows, goal))),
                }
            })
            .collect();
        let goal = match goal {
            Some(key) if setup.goal_by_report_dates() => {
                let events: Vec<RawEvent> = self.days.values().flatten().cloned().collect();
                report_date_goals(
                    &report_tz_groups(&events, setup.req.report_tz, side.span),
                    key,
                )
            }
            _ => setup.goal_readings(&folds),
        };
        (setup.readings(plan, kind, folds), goal)
    }
}

/// The parts of one report this layer produces.
pub(crate) struct Produced {
    pub(crate) built: BuiltSeries,
    req: ReportRequest,
}

pub(crate) fn produce(report: &Value, fixture: &Fixture) -> Produced {
    let query = &report["request"]["query"];
    let now = timestamp(&report["response"], "generated_at");
    let req = validate_report_query(ReportQuery {
        from: query["from"].as_str().expect("from"),
        to: query["to"].as_str().expect("to"),
        timezone: query["timezone"].as_str(),
        compare: query["compare"].as_str(),
        project_timezone: &fixture.project_timezone,
        now,
    })
    .expect("fixture query is valid");
    let metric = parse_metric(query["metric"].as_str()).expect("metric");
    let interval = SeriesInterval::parse(query["interval"].as_str()).expect("interval");
    let goal = query["goal_id"].as_str().map(|goal_id| {
        &fixture
            .goals
            .iter()
            .find(|spec| spec.goal_id == goal_id)
            .unwrap_or_else(|| panic!("{goal_id} in project.goals"))
            .key
    });
    let setup = SeriesSetup {
        req: &req,
        metric,
        interval,
        project_days: ProjectDays::new(&fixture.history, None),
        first_analytic_date: fixture.first_analytic_date,
        agg_floor: None,
        raw_floor: None,
        force_raw: false,
        goal,
    };
    let plan = setup
        .plan(setup.previous_period(), &BTreeMap::new())
        .expect("plan");
    let (current, current_goal) = fixture.readings(&setup, &plan, SideKind::Current);
    let (previous, previous_goal) = plan
        .previous_side()
        .map(|_| fixture.readings(&setup, &plan, SideKind::Previous))
        .unzip();
    let goals = SeriesGoals {
        current: current_goal,
        previous: previous_goal,
    };
    let processed_until = timestamp(&report["response"]["freshness"], "processed_until");
    let built = setup.build(
        &plan,
        &fixture.gaps,
        &current,
        previous.as_ref(),
        &goals,
        processed_until,
    );
    Produced { built, req }
}

/// Numbers as numbers and instants in one spelling (`Z` vs `+00:00`).
pub(crate) fn normalized(value: &Value) -> Value {
    match as_numbers(value) {
        Value::String(text) => {
            DateTime::parse_from_rfc3339(&text).map_or(Value::String(text), |t| {
                json!(
                    t.with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::AutoSi, true)
                )
            })
        }
        Value::Array(items) => Value::Array(items.iter().map(normalized).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), normalized(item)))
                .collect(),
        ),
        other => other,
    }
}

/// Series without `filter` (S9).
fn in_scope(report: &Value) -> bool {
    report["request"]["query"].get("filter").is_none()
}

/// Compares every S1 series of a fixture; returns how many it compared.
fn assert_series(file: &str, golden: &Value) -> usize {
    let series: Vec<(usize, &Value)> = reports(golden, "getTimeseriesReport")
        .into_iter()
        .enumerate()
        .filter(|(_, report)| in_scope(report))
        .collect();
    for (index, report) in &series {
        let environment = report["request"]["query"]["environment"]
            .as_str()
            .expect("environment");
        let fixture = fixture(golden, environment);
        let produced = produce(report, &fixture);
        let response = &report["response"];
        let label = format!("{file} series {index}");
        let built = &produced.built;
        let mut data = json!({ "timeseries": built.timeseries });
        if let Some(echo) = &built.comparison {
            data["comparison"] = echo.clone();
        }
        assert!(built.compare_error.is_none(), "{label}: comparison refused");
        assert_eq!(
            normalized(&data),
            normalized(&response["data"]),
            "{label}: data"
        );
        assert_eq!(
            gap_instants(&data_gaps_json(&built.data_gaps)),
            gap_instants(&response["data_gaps"]),
            "{label}: data_gaps"
        );
        let req = &produced.req;
        assert_eq!(
            req.report_timezone, response["period"]["timezone"],
            "{label}: period.timezone"
        );
        assert_eq!(
            period_incomplete(req.period, req.report_tz, req.now),
            response["period"]["is_current_interval_incomplete"],
            "{label}: is_current_interval_incomplete"
        );
        assert_eq!(
            built.freshness.is_complete, response["freshness"]["is_complete"],
            "{label}: freshness.is_complete"
        );
    }
    series.len()
}

fn golden(text: &str) -> Value {
    serde_json::from_str(text).expect("golden fixture")
}

#[test]
fn golden_35_calendar_series_from_fixture() {
    // Weeks from Monday and months from the 1st, clipped by 28.01–03.03;
    // bounce with today up to now and a paired 0/0; a day in a gap and a
    // paired point in it; now at the first instant of the day; 1 µs visit.
    // Report 6: hourly counters with today up to now.
    let case = golden(include_str!(
        "../../../docs/contracts/fixtures/golden/35-calendar-series.json"
    ));
    assert_eq!(assert_series("35", &case), 8);
}

#[test]
fn golden_36_goal_series_from_fixture() {
    // A server goal: conversion null no_visitor_identity; a browser goal:
    // converted visitor-days over the day's visitor-days (3-05 rule).
    let case = golden(include_str!(
        "../../../docs/contracts/fixtures/golden/36-goals-report.json"
    ));
    assert_eq!(assert_series("36", &case), 2);
}

#[test]
fn golden_49_series_incomplete_baseline_from_fixture() {
    // Every point previous null incomplete_baseline, last point incomplete.
    let case = golden(include_str!(
        "../../../docs/contracts/fixtures/golden/49-series-incomplete-baseline.json"
    ));
    assert_eq!(assert_series("49", &case), 4);
}

#[test]
fn golden_series_over_dst_and_timezone_history() {
    // 34: daily and hourly visitors on the 23- and 25-hour Kyiv days
    //     (hourly visitors unique within the hour);
    // 40: UTC → New York, the 29-hour 12.11 in hours and its comparison;
    // 41: Kiritimati → Pago Pago → UTC, the 38-hour 12.11 with two salts.
    for (file, text, count) in [
        (
            "34",
            include_str!("../../../docs/contracts/fixtures/golden/34-hour-dst.json"),
            4,
        ),
        (
            "40",
            include_str!("../../../docs/contracts/fixtures/golden/40-timezone-rollback.json"),
            3,
        ),
        (
            "41",
            include_str!("../../../docs/contracts/fixtures/golden/41-timezone-floor-history.json"),
            1,
        ),
    ] {
        assert_eq!(assert_series(file, &golden(text)), count, "{file}");
    }
}

#[test]
fn golden_hourly_visits_and_paired_hours_from_fixture() {
    // 47: visits and their metrics in the hour of the first event's
    //     accepted_at (reports 0–3), the hourly conversion unique within
    //     the hour (4; 6–9 have filters — S9);
    // 48: hours paired by elapsed time over DST, the day's last hour to the
    //     paired day's end, today's paired hour cut at until.
    for (file, text, count) in [
        (
            "47",
            include_str!("../../../docs/contracts/fixtures/golden/47-hour-visits-conversion.json"),
            5,
        ),
        (
            "48",
            include_str!("../../../docs/contracts/fixtures/golden/48-hour-dst-compare.json"),
            5,
        ),
    ] {
        assert_eq!(assert_series(file, &golden(text)), count, "{file}");
    }
}
