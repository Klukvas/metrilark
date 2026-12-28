//! Golden goal fixtures 26/36 (3-05 S5) and the overview with `goal_id` (S6), driven from the fixture JSON.
//!
//! Inputs → accepted events (`golden_inputs`) → F per project-day
//! (`metrilark_metrics::build_day`, the worker's own fold) → `agg_dim` cells
//! and day visitors, as `getGoalsReport` reads them from `agg_dim_daily` and
//! the overview fold. Goals come from `project.goals`, gaps from
//! `project.data_gaps`, the period, timezone, comparison and `now` from each
//! request (`now` = the expected `generated_at`). The rows and the
//! `comparison` echo are assembled by `assemble_goals_data`, the gap list by
//! `select_for_report` + `data_gaps_json`, the overview metrics by
//! `assemble_metrics` + `overview_metrics_with_goal` — the handler's own functions.
//!
//! Compared with the fixture: the whole `data` object of every
//! `getGoalsReport`, and of every `getOverviewReport` with `goal_id` and
//! without `filter` (26, 04, 10, 39, 47 — the KPI fold of the same days plus the
//! goal's `conversion_rate` and `goal_events`, numbers as numbers); `data_gaps`
//! as instants;
//! `period.timezone` and `is_current_interval_incomplete`;
//! `freshness.is_complete` from the fixture's `processed_until`.
//!
//! Not produced here: `scope`, `version`, `metrics_v`, `processed_until`
//! itself (a ClickHouse checkpoint); the routing of days to aggregates or raw
//! (every fixture day is complete, so both give the same F — asserted);
//! floors (the fixtures have none, so no `history_not_retained` /
//! `raw_not_retained` comparison errors); `getTimeseriesReport` with
//! `goal_id` (36, reports 3–4) belongs to 3-10; refused inputs (05) are
//! outside this layer.
//!
//! In a foreign timezone (04, 36 report 1) the sides are read as the handler
//! reads them there: the KPI from `agg_15m` by report dates
//! (`fold_buckets`), the goal cells from the accepted events of the
//! actual interval by the report's local date (`report_tz_goal_cells`, what
//! `goal_report_tz.ch.sql` groups).

use crate::collect::{Agg15mBucket, fold_buckets};
use crate::compare::{CompareMode, PreviousPeriod};
use crate::comparison::{actual_interval, comparison_echo, comparison_interval, period_dates};
use crate::freshness::freshness_with_history;
use crate::gaps::Interval;
use crate::gaps::{
    DataGap, GapReason, data_gaps_json, interval_unavailable, merge_gaps, select_for_report,
};
use crate::goal_rows::{
    GoalSpec, GoalsBaseline, GoalsPeriodSide, assemble_goals_data, goals_baseline,
    overview_metrics_with_goal,
};
use crate::goals::{GoalDimCell, VisitorsSide, goal_dim_key};
use crate::golden_inputs::{InputEvent, input_events, timestamp};
use crate::overview::{SideTotals, assemble_metrics, comparison_side, period_incomplete};
use crate::period::Period;
use crate::report_tz_goals::{ReportDayEvents, report_tz_goal_cells};
use crate::request::{ReportQuery, ReportRequest, validate_report_query};
use crate::routing::matching_day_cut;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use metrilark_metrics::{BillClass, DayTotals, DeviceType, RawEvent, SourceCursor, build_day};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// F of one project-day, reduced to what the goals report reads.
#[derive(Debug, Default, Clone)]
struct DayFold {
    cells: Vec<GoalDimCell>,
    totals: DayTotals,
    agg_15m: Vec<Agg15mBucket>,
}

/// One environment of a fixture: F per analytic day, and the accepted
/// events themselves for the foreign-timezone goal cells.
pub(crate) struct Folds {
    by_day: BTreeMap<NaiveDate, DayFold>,
    events: Vec<RawEvent>,
}

pub(crate) fn raw_event(input: &InputEvent, project_tz: &str) -> RawEvent {
    RawEvent {
        organization_id: Default::default(),
        project_id: Default::default(),
        environment_id: Default::default(),
        generation: 1,
        source_class: input.source_class,
        event_id: input.event_id.clone(),
        accepted_at: input.accepted_at,
        analytic_date: input.analytic_date,
        project_tz: project_tz.into(),
        batch_index: 0,
        journal_txid: 1,
        journal_seq: 1,
        ver: 1,
        mapping_v: 1,
        schema_version: 1,
        cleaner_version: 1,
        config_version: 1,
        visitor_id: input.visitor_id,
        name: input.name.clone(),
        occurred_at: input.occurred_at,
        t_raw: input.t_raw,
        late: false,
        clock_skew: false,
        host: "example.com".into(),
        path: input.path.clone(),
        referrer_host: input.referrer_host.clone(),
        referrer_source: input.referrer_source.clone(),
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
        device_type: if input.is_bot {
            DeviceType::Bot
        } else {
            DeviceType::Desktop
        },
        properties: Default::default(),
        redacted_rules: Default::default(),
        redacted_keys: Default::default(),
        removed_keys: Vec::new(),
        has_business_key: false,
        bill_class: if input.pageview_id.is_empty() {
            BillClass::Billable
        } else {
            BillClass::Diagnostic
        },
        pageview_id: input.pageview_id.clone(),
        engaged_ms: input.engaged_ms,
    }
}

/// F per analytic date of one environment.
pub(crate) fn day_folds(golden: &Value, environment: &str) -> Folds {
    let tz_name = golden["project"]["timezone"].as_str().expect("timezone");
    let tz: Tz = tz_name.parse().expect("project tz");
    let events: Vec<RawEvent> = input_events(golden, tz)
        .iter()
        .filter(|input| input.environment == environment)
        .map(|input| raw_event(input, tz_name))
        .collect();
    let mut by_day: BTreeMap<NaiveDate, Vec<RawEvent>> = BTreeMap::new();
    for event in &events {
        by_day
            .entry(event.analytic_date)
            .or_default()
            .push(event.clone());
    }
    let source = SourceCursor {
        epoch: 1,
        txid: 1,
        seq: 1,
    };
    let by_day = by_day
        .into_iter()
        .map(|(date, events)| {
            let built_at = events.iter().map(|e| e.accepted_at).max().expect("events");
            let day = build_day(&events, source, built_at);
            let totals = day
                .agg_day
                .as_ref()
                .map_or_else(DayTotals::default, DayTotals::from_agg_day);
            let cells = day
                .agg_dim
                .iter()
                .filter(|r| r.dimension == "path" || r.dimension == "name")
                .map(|r| GoalDimCell {
                    analytic_date: date,
                    source_class: r.source_class.as_str().to_string(),
                    value: r.value.clone(),
                    events: r.events,
                    pageviews: r.pageviews,
                    visitor_days: r.visitor_days,
                    pageview_visitor_days: r.pageview_visitor_days,
                })
                .collect();
            // As `load_agg_15m` reads them: no visitors in a bucket.
            let agg_15m = day
                .agg_15m
                .iter()
                .map(|b| Agg15mBucket {
                    analytic_date: b.analytic_date,
                    bucket_utc: b.bucket_utc,
                    totals: DayTotals {
                        visitors: 0,
                        visits: b.visits,
                        pageviews: b.pageviews,
                        events: b.events,
                        server_events: b.server_events,
                        visit_pageviews: b.visit_pageviews,
                        bounces: b.bounces,
                        duration_us: b.duration_us,
                    },
                })
                .collect();
            (
                date,
                DayFold {
                    cells,
                    totals,
                    agg_15m,
                },
            )
        })
        .collect();
    Folds { by_day, events }
}

/// What `goal_report_tz.ch.sql` returns for an interval: one group per
/// accepted event, dated by the report's local date of `accepted_at`.
pub(crate) fn report_tz_groups(
    events: &[RawEvent],
    report_tz: Tz,
    interval: Interval,
) -> Vec<ReportDayEvents> {
    events
        .iter()
        .filter(|e| interval.start <= e.accepted_at && e.accepted_at < interval.end)
        .map(|e| ReportDayEvents {
            report_date: e.accepted_at.with_timezone(&report_tz).date_naive(),
            source_class: e.source_class,
            name: e.name.clone(),
            path: e.path.clone(),
            visitor_id: e.visitor_id,
            device_type: e.device_type,
            bill_class: e.bill_class,
            events: 1,
        })
        .collect()
}

pub(crate) fn goal_specs(golden: &Value) -> Vec<GoalSpec> {
    golden["project"]["goals"]
        .as_array()
        .expect("project.goals")
        .iter()
        .map(|goal| GoalSpec {
            goal_id: goal["id"].as_str().expect("goal id").to_owned(),
            name: goal["name"].as_str().expect("goal name").to_owned(),
            key: goal_dim_key(&goal["match"]).expect("goal match"),
        })
        .collect()
}

pub(crate) fn merged_gaps(
    golden: &Value,
    environment: &str,
) -> Vec<(DateTime<Utc>, DateTime<Utc>, GapReason)> {
    let rows = golden["project"]["data_gaps"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    merge_gaps(
        rows.iter()
            .filter(|gap| gap["environment"] == environment)
            .map(|gap| {
                let reason = gap["reason"].as_str().expect("gap reason");
                (
                    timestamp(gap, "from"),
                    timestamp(gap, "to"),
                    GapReason::parse(reason).expect("known gap reason"),
                )
            })
            .collect(),
    )
}

/// One side of the report: cells and day totals of its days.
struct SideData {
    days: Vec<NaiveDate>,
    cells: Vec<GoalDimCell>,
    totals: DayTotals,
}

/// The handler's two readings: by analytic day in the project timezone; in a
/// foreign one the KPI from `agg_15m` by report dates (`fold_buckets`)
/// and the goal cells from raw events of the actual interval.
fn side_data(
    folds: &Folds,
    req: &ReportRequest,
    period: Period,
    until: Option<DateTime<Utc>>,
) -> SideData {
    let days = period_dates(period);
    for day in &days {
        // Complete days only: aggregates and raw give the same F.
        let cut = matching_day_cut(*day, None, req.report_tz, req.now);
        assert!(!cut.partial, "harness drives complete days only: {day}");
    }
    if !req.matches_project_timezone {
        let buckets: Vec<Agg15mBucket> = folds
            .by_day
            .values()
            .flat_map(|f| f.agg_15m.iter().cloned())
            .collect();
        let interval =
            actual_interval(period, req.report_tz, until, req.now).expect("side interval");
        let groups = report_tz_groups(&folds.events, req.report_tz, interval);
        return SideData {
            cells: ["path", "name"]
                .into_iter()
                .flat_map(|dimension| report_tz_goal_cells(&groups, dimension))
                .collect(),
            totals: fold_buckets(&buckets, interval),
            days,
        };
    }
    let picked: Vec<&DayFold> = days.iter().filter_map(|d| folds.by_day.get(d)).collect();
    SideData {
        cells: picked
            .iter()
            .flat_map(|f| f.cells.iter().cloned())
            .collect(),
        totals: picked
            .iter()
            .fold(DayTotals::default(), |sum, f| sum.saturating_add(f.totals)),
        days,
    }
}

pub(crate) fn validated(golden: &Value, report: &Value) -> ReportRequest {
    let query = &report["request"]["query"];
    validate_report_query(ReportQuery {
        from: query["from"].as_str().expect("from"),
        to: query["to"].as_str().expect("to"),
        timezone: query["timezone"].as_str(),
        compare: query["compare"].as_str(),
        project_timezone: golden["project"]["timezone"].as_str().expect("timezone"),
        now: timestamp(&report["response"], "generated_at"),
    })
    .expect("fixture query is valid")
}

/// `data_gaps` with instants parsed: `Z` and `+00:00` name the same moment.
pub(crate) fn gap_instants(gaps: &Value) -> Vec<(DateTime<Utc>, DateTime<Utc>, Value, Value)> {
    gaps.as_array()
        .expect("data_gaps")
        .iter()
        .map(|g| {
            (
                timestamp(g, "from"),
                timestamp(g, "to"),
                g["reason"].clone(),
                g.get("in_comparison").cloned().unwrap_or(json!(false)),
            )
        })
        .collect()
}

/// The envelope parts and `data` of one report, from our functions.
pub(crate) struct Produced {
    pub(crate) data: Value,
    pub(crate) data_gaps: Value,
    period_timezone: String,
    incomplete: bool,
    pub(crate) is_complete: bool,
}

/// Both sides of one report as the handler has them before assembly: the
/// request, the comparison, the gap list and each side's F.
struct Sides {
    req: ReportRequest,
    prev: Option<PreviousPeriod>,
    gaps: Vec<DataGap>,
    current: SideData,
    unavailable: bool,
    previous: Option<SideData>,
    prev_unavailable: bool,
}

fn sides(
    golden: &Value,
    report: &Value,
    folds: &Folds,
    merged: &[(DateTime<Utc>, DateTime<Utc>, GapReason)],
) -> Sides {
    let req = validated(golden, report);
    let first = golden["project"]["first_analytic_date"]
        .as_str()
        .map(|d| d.parse::<NaiveDate>().expect("first_analytic_date"));
    let current_interval =
        actual_interval(req.period, req.report_tz, None, req.now).expect("current interval");
    let prev = comparison_side(req.period, req.report_tz, req.now, first, req.compare);
    let prev_interval = comparison_interval(prev.as_ref(), req.report_tz, req.now);
    Sides {
        gaps: select_for_report(merged, current_interval, prev_interval),
        current: side_data(folds, &req, req.period, None),
        unavailable: interval_unavailable(current_interval, merged),
        previous: prev
            .as_ref()
            .filter(|p| !p.incomplete_baseline)
            .map(|p| side_data(folds, &req, p.period, p.until)),
        prev_unavailable: prev_interval.is_some_and(|i| interval_unavailable(i, merged)),
        prev,
        req,
    }
}

impl Sides {
    fn goal_side<'a>(side: &'a SideData, unavailable: bool) -> GoalsPeriodSide<'a> {
        GoalsPeriodSide {
            cells: &side.cells,
            days: &side.days,
            unavailable,
            visitors: VisitorsSide {
                visitors: side.totals.visitors,
                unavailable,
            },
        }
    }

    fn goal_current(&self) -> GoalsPeriodSide<'_> {
        Self::goal_side(&self.current, self.unavailable)
    }

    fn goal_baseline(&self) -> GoalsBaseline<'_> {
        goals_baseline(
            self.req.compare,
            self.prev.as_ref(),
            false,
            self.previous
                .as_ref()
                .map(|side| Self::goal_side(side, self.prev_unavailable)),
        )
    }

    fn produced(&self, report: &Value, data: Value) -> Produced {
        let req = &self.req;
        let processed_until = timestamp(&report["response"]["freshness"], "processed_until");
        Produced {
            data,
            data_gaps: data_gaps_json(&self.gaps),
            period_timezone: req.report_timezone.to_owned(),
            incomplete: period_incomplete(req.period, req.report_tz, req.now),
            is_complete: freshness_with_history(
                processed_until,
                req.period,
                req.report_tz,
                req.now,
                None,
            )
            .is_complete,
        }
    }
}

/// `getGoalsReport`: every goal's row.
pub(crate) fn produce_goals(
    golden: &Value,
    report: &Value,
    specs: &[GoalSpec],
    folds: &Folds,
    merged: &[(DateTime<Utc>, DateTime<Utc>, GapReason)],
) -> Produced {
    let sides = sides(golden, report, folds, merged);
    let data = assemble_goals_data(
        specs,
        sides.goal_current(),
        &sides.goal_baseline(),
        sides.req.matches_project_timezone,
    );
    sides.produced(report, data)
}

/// `getOverviewReport`: the KPI fold, and with `goal_id` the goal's
/// `conversion_rate` and `goal_events` after it (the handler's order).
pub(crate) fn produce_overview(
    golden: &Value,
    report: &Value,
    spec: Option<&GoalSpec>,
    folds: &Folds,
    merged: &[(DateTime<Utc>, DateTime<Utc>, GapReason)],
) -> Produced {
    let sides = sides(golden, report, folds, merged);
    let req = &sides.req;
    let incomplete_baseline = sides.prev.as_ref().is_some_and(|p| p.incomplete_baseline);
    let metrics = assemble_metrics(
        SideTotals {
            totals: sides.current.totals,
            unavailable: sides.unavailable,
        },
        sides.previous.as_ref().map(|side| SideTotals {
            totals: side.totals,
            unavailable: sides.prev_unavailable,
        }),
        req.compare,
        incomplete_baseline,
        req.matches_project_timezone,
    );
    let metrics = match spec {
        Some(spec) => overview_metrics_with_goal(
            metrics,
            spec,
            sides.goal_current(),
            &sides.goal_baseline(),
            req.matches_project_timezone,
        ),
        None => metrics,
    };
    let mut data = json!({ "metrics": metrics });
    if req.compare == CompareMode::PreviousPeriod
        && let Some(previous) = &sides.prev
    {
        data["comparison"] = comparison_echo(previous);
    }
    sides.produced(report, data)
}

fn assert_envelope(produced: &Produced, response: &Value, label: &str) {
    assert_eq!(
        gap_instants(&produced.data_gaps),
        gap_instants(&response["data_gaps"]),
        "{label}: data_gaps"
    );
    assert_eq!(
        produced.period_timezone, response["period"]["timezone"],
        "{label}: period.timezone"
    );
    assert_eq!(
        produced.incomplete, response["period"]["is_current_interval_incomplete"],
        "{label}: is_current_interval_incomplete"
    );
    assert_eq!(
        produced.is_complete, response["freshness"]["is_complete"],
        "{label}: freshness.is_complete"
    );
}

pub(crate) fn reports<'a>(golden: &'a Value, operation: &str) -> Vec<&'a Value> {
    golden["expected"]["reports"]
        .as_array()
        .expect("reports")
        .iter()
        .filter(|r| r["request"]["operation"] == operation)
        .collect()
}

#[test]
fn golden_36_goals_reports_from_fixture() {
    // Browser /Done 2 and 1/2, signup 3 and 1/2, server signup 1 and
    // no_visitor_identity; vs an empty 10.11 (report 0), a foreign timezone
    // (report 1), a day wholly in a gap (report 2).
    let golden: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/fixtures/golden/36-goals-report.json"
    ))
    .expect("golden 36");
    let specs = goal_specs(&golden);
    let goal_reports = reports(&golden, "getGoalsReport");
    assert_eq!(goal_reports.len(), 3);
    for (index, report) in goal_reports.iter().enumerate() {
        let environment = report["request"]["query"]["environment"]
            .as_str()
            .expect("environment");
        let folds = day_folds(&golden, environment);
        let merged = merged_gaps(&golden, environment);
        let produced = produce_goals(&golden, report, &specs, &folds, &merged);
        let response = &report["response"];
        let label = format!("36 report {index}");
        assert_eq!(produced.data, response["data"], "{label}: data");
        assert_envelope(&produced, response, &label);
    }
    // 36 reports 3–4 are getTimeseriesReport with goal_id: ticket 3-10.
    assert_eq!(reports(&golden, "getTimeseriesReport").len(), 2);
}

/// JSON numbers as numbers: the fixtures write `120.0` (26) and `90` (10)
/// for the same kind of value, the handler writes a float for both.
pub(crate) fn as_numbers(value: &Value) -> Value {
    match value {
        Value::Number(n) => n
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or_else(|| value.clone(), Value::Number),
        Value::Array(items) => Value::Array(items.iter().map(as_numbers).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), as_numbers(item)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Every `getOverviewReport` with `goal_id` and without `filter` of a
/// fixture: the whole `data` object and the envelope parts, from the
/// overview fold plus the goal row. Filters are not applied by the overview
/// yet (39 with `filter` stays outside).
fn assert_overview_with_goal(file: &str, golden: &Value) -> usize {
    let specs = goal_specs(golden);
    let overview: Vec<&Value> = reports(golden, "getOverviewReport")
        .into_iter()
        .filter(|r| r["request"]["query"].get("goal_id").is_some())
        .filter(|r| r["request"]["query"].get("filter").is_none())
        .collect();
    for report in &overview {
        let goal_id = report["request"]["query"]["goal_id"]
            .as_str()
            .expect("goal_id");
        let spec = specs
            .iter()
            .find(|s| s.goal_id == goal_id)
            .unwrap_or_else(|| panic!("{file}: {goal_id} in project.goals"));
        let environment = report["request"]["query"]["environment"]
            .as_str()
            .expect("environment");
        let folds = day_folds(golden, environment);
        let merged = merged_gaps(golden, environment);
        let produced = produce_overview(golden, report, Some(spec), &folds, &merged);
        let label = format!("{file} {goal_id}");
        assert_eq!(
            as_numbers(&produced.data),
            as_numbers(&report["response"]["data"]),
            "{label}: data"
        );
        assert_envelope(&produced, &report["response"], &label);
    }
    overview.len()
}

#[test]
fn golden_26_overview_with_goal_id_from_fixture() {
    // /Done vs /done, browser vs server signup: each overview-with-goal_id
    // report is the base KPI (visitors 2, …, duration 120 s) followed by the
    // goal's conversion_rate (1/2, 1/2, null no_visitor_identity) and
    // goal_events (2, 2, 2). 36 has no overview report.
    let golden: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/fixtures/golden/26-goal-matching.json"
    ))
    .expect("golden 26");
    assert_eq!(assert_overview_with_goal("26", &golden), 3);
    let golden_36: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/fixtures/golden/36-goals-report.json"
    ))
    .expect("golden 36");
    assert!(reports(&golden_36, "getOverviewReport").is_empty());
}

#[test]
fn golden_overview_with_goal_id_in_other_fixtures() {
    // 04 (a foreign timezone) has its own test below;
    // 10: zero baseline — conversion 1/2 with previous 0/0 no_denominator;
    // 39 report 0: conversion 2/2, goal_events 3 without filters;
    // 47 report 5: the day conversion 1/2 (not an average of hours).
    // Outside: 05 (its inputs include events refused as event_too_old, which
    // `golden_inputs` does not model).
    for (file, text, count) in [
        (
            "10",
            include_str!("../../../docs/contracts/fixtures/golden/10-zero-baseline.json"),
            1,
        ),
        (
            "39",
            include_str!("../../../docs/contracts/fixtures/golden/39-filter-levels.json"),
            1,
        ),
        (
            "47",
            include_str!("../../../docs/contracts/fixtures/golden/47-hour-visits-conversion.json"),
            1,
        ),
    ] {
        let golden: Value = serde_json::from_str(text).expect("golden");
        assert_eq!(assert_overview_with_goal(file, &golden), count, "{file}");
    }
}

#[test]
fn golden_04_overviews_in_both_timezones() {
    // One event at 22:30Z on 11.11 (00:30 on 12.11 in Kyiv): in Kyiv it is
    // the 12th's visit (report 0); in UTC the 11th's, with visitors null
    // (reports 1 and 3) and nothing on the 12th (report 2). Report 1 has the
    // goal: goal_events 1 by the UTC date of accepted_at, conversion null
    // timezone_differs_from_project. Report 3 compares with an empty 10.11.
    let golden: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/fixtures/golden/04-report-timezone.json"
    ))
    .expect("golden 04");
    let specs = goal_specs(&golden);
    let overview = reports(&golden, "getOverviewReport");
    assert_eq!(overview.len(), 4);
    for (index, report) in overview.iter().enumerate() {
        let query = &report["request"]["query"];
        let spec = query["goal_id"]
            .as_str()
            .map(|id| specs.iter().find(|s| s.goal_id == id).expect("goal"));
        let environment = query["environment"].as_str().expect("environment");
        let folds = day_folds(&golden, environment);
        let merged = merged_gaps(&golden, environment);
        let produced = produce_overview(&golden, report, spec, &folds, &merged);
        let label = format!("04 report {index}");
        assert_eq!(
            as_numbers(&produced.data),
            as_numbers(&report["response"]["data"]),
            "{label}: data"
        );
        assert_envelope(&produced, &report["response"], &label);
    }
}
