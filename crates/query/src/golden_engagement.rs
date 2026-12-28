//! `time_on_page` of `getBreakdownReport` (ADR-0011) from the case
//! `engagement/14-path-report`: inputs → raw days → the report population →
//! rows, `(other)`, comparison and filters — `data` whole. The goal report
//! runs through the goal harness. A built day (`agg_dim_daily`) must give the
//! rows its raw day gives.

use crate::breakdown::{BreakdownFold, DayDimRows, DimTotals, assemble_breakdown, fold_breakdown};
use crate::breakdown_goal::goal_side_reads;
use crate::comparison::comparison_echo;
use crate::filter::ReportFilter;
use crate::golden_breakdown_goal::{assert_breakdowns_with_goal, raw_days};
use crate::golden_goals::{as_numbers, reports, validated};
use crate::overview::comparison_side;
use crate::period::Period;
use crate::population::{DayCut, population_day_dim};
use crate::request::ReportRequest;
use crate::timeseries::DayBounds;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::{PopulationWindow, RawEvent, SourceCursor, Unfiltered, build_day};
use serde_json::{Value, json};
use std::collections::BTreeMap;

type RawDays = BTreeMap<NaiveDate, Vec<RawEvent>>;

/// Goal-less reports of the case: four of `path`, one of `entry_path`.
const REPORTS: usize = 5;

fn case() -> Value {
    serde_json::from_str(include_str!(
        "../../../docs/contracts/fixtures/engagement/14-path-report.json"
    ))
    .expect("engagement 14")
}

fn filter_of(query: &Value) -> ReportFilter {
    let expressions: Vec<String> = query["filter"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|value| value.as_str().expect("expression").to_owned())
        .collect();
    ReportFilter::parse(&expressions).expect("filter")
}

/// One side read raw, by the days and windows every raw breakdown reads.
fn side(
    days: &RawDays,
    req: &ReportRequest,
    (period, until): (Period, Option<DateTime<Utc>>),
    (dimension, filter): (&str, &ReportFilter),
    limit: usize,
) -> BreakdownFold {
    let rows: Vec<DayDimRows> =
        goal_side_reads(req, DayBounds::Local(req.report_tz), period, until)
            .into_iter()
            .filter_map(|(date, window)| {
                let cut = DayCut {
                    before: window.before,
                    window: PopulationWindow {
                        from: window.from,
                        before: window.before,
                    },
                };
                Some(population_day_dim(days.get(&date)?, cut, filter, dimension, None).0)
            })
            .collect();
    fold_breakdown(&rows, limit, None)
}

fn produce(golden: &Value, report: &Value) -> Value {
    let query = &report["request"]["query"];
    let dimension = report["request"]["path"]["dimension"]
        .as_str()
        .expect("dimension");
    let days = raw_days(golden, "production");
    let limit = query["limit"].as_u64().unwrap_or(10) as u32;
    let req = validated(golden, report);
    let filter = filter_of(query);
    let form = (dimension, &filter);
    let first = golden["project"]["first_analytic_date"]
        .as_str()
        .map(|date| date.parse::<NaiveDate>().expect("first_analytic_date"));

    let current = side(&days, &req, (req.period, None), form, limit as usize);
    let previous = comparison_side(req.period, req.report_tz, req.now, first, req.compare);
    let previous_fold = previous
        .as_ref()
        .map(|p| side(&days, &req, (p.period, p.until), form, 1000));
    let breakdown = assemble_breakdown(
        dimension,
        limit,
        &current,
        previous_fold.as_ref(),
        req.compare,
        false,
        req.matches_project_timezone,
        false,
        false,
    );
    let mut data = json!({ "breakdown": breakdown });
    if !filter.is_empty() {
        data["filters"] = filter.to_json();
    }
    if let Some(p) = &previous {
        data["comparison"] = comparison_echo(p);
    }
    data
}

#[test]
fn engagement_14_breakdown_reports_from_fixture() {
    let golden = case();
    let cases: Vec<&Value> = reports(&golden, "getBreakdownReport")
        .into_iter()
        .filter(|report| report["request"]["query"].get("goal_id").is_none())
        .collect();
    assert_eq!(cases.len(), REPORTS);
    for report in cases {
        assert_eq!(
            as_numbers(&produce(&golden, report)),
            as_numbers(&report["response"]["data"]),
            "engagement 14: {}",
            report["request"]
        );
    }
}

#[test]
fn engagement_14_breakdown_with_goal_from_fixture() {
    assert_eq!(assert_breakdowns_with_goal("engagement 14", &case()), 1);
}

#[test]
fn a_built_day_gives_the_time_on_page_of_its_raw_day() {
    let source = SourceCursor {
        epoch: 1,
        txid: 1,
        seq: 1,
    };
    for (date, events) in raw_days(&case(), "production") {
        let mut built = DayDimRows::default();
        for row in build_day(&events, source, Utc::now()).agg_dim {
            if row.dimension == "path" {
                built.push(row.value.clone(), DimTotals::from(&row));
            }
        }
        let (raw, _) = population_day_dim(&events, DayCut::default(), &Unfiltered, "path", None);
        assert_eq!(built, raw, "{date}");
        assert!(
            built.by_value.values().any(|t| t.engaged_pageviews > 0),
            "{date}: the day has reports"
        );
    }
}

/// In a foreign timezone a side reads raw days by its own dates: 11 November
/// of Honolulu holds the events of 12 November of the project.
#[test]
fn a_foreign_timezone_counts_the_reports_of_its_dates() {
    let golden = case();
    let mut report = reports(&golden, "getBreakdownReport")[1].clone();
    report["request"]["query"] = json!({"environment": "production", "from": "2026-11-11",
        "to": "2026-11-11", "timezone": "Pacific/Honolulu", "compare": "none"});
    let data = produce(&golden, &report);
    let row = &data["breakdown"]["rows"][0];
    let metric = row["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .find(|metric| metric["key"] == "time_on_page")
        .expect("time_on_page");
    assert_eq!(row["value"], "/");
    assert_eq!(metric["value"], json!(22.5));
    assert_eq!(metric["denominator"], json!(2));
}
