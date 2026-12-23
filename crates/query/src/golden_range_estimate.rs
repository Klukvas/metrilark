//! `getRangeEstimate` DTO cases (`fixtures/dto/range-estimate.json`) through
//! the estimate the handler runs: the report's route, its limits and, for
//! a series, its own planner. Whole `response` objects are compared.
//!
//! The fixture gives no row counts; every day of the fixture span carries
//! 580 000 events, so 20 M rows hold 34 days (`allowed_period` of the
//! budget cases: 2026-10-08 … 2026-11-10, `max_days` 34).

use crate::estimate::{EstimateInputs, estimate_limits, range_estimate, series_limits};
use crate::period::{parse_date, shift_days};
use crate::report_route::{RouteForm, RouteReport, report_route, timeseries_route};
use crate::request::{ReportQuery, validate_report_query};
use crate::routing::{AggDayMarker, CURRENT_METRICS_V, DayFacts, SourceCursor};
use crate::timeseries::{ProjectDays, SeriesInterval, SeriesSetup, parse_metric};
use chrono::{NaiveDate, TimeZone, Utc};
use metrilark_ingestion::time::TimezoneHistory;
use serde_json::Value;
use std::collections::BTreeMap;

const EVENTS_PER_DAY: u64 = 580_000;

fn facts_over(from: NaiveDate, to: NaiveDate) -> BTreeMap<NaiveDate, DayFacts> {
    let mut facts = BTreeMap::new();
    let mut day = from;
    while day <= to {
        facts.insert(
            day,
            DayFacts {
                marker: Some(AggDayMarker {
                    metrics_v: CURRENT_METRICS_V,
                    source: SourceCursor {
                        epoch: 1,
                        txid: 1,
                        seq: 1,
                    },
                    events: EVENTS_PER_DAY,
                }),
                max_dirty: None,
            },
        );
        day = day.succ_opt().expect("date");
    }
    facts
}

fn context_date(case: &Value, fixture: &Value, key: &str) -> Option<NaiveDate> {
    case["context"][key]
        .as_str()
        .or_else(|| fixture["context"][key].as_str())
        .map(|raw| parse_date(raw, "context").expect("context date"))
}

fn estimate_case(fixture: &Value, case: &Value) -> Value {
    let request = &case["request"];
    let project_timezone = fixture["context"]["project_timezone"]
        .as_str()
        .expect("project_timezone");
    let req = validate_report_query(ReportQuery {
        from: request["from"].as_str().expect("from"),
        to: request["to"].as_str().expect("to"),
        timezone: request["timezone"].as_str(),
        compare: request["compare"].as_str(),
        project_timezone,
        now: Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap(),
    })
    .expect("fixture request is valid");
    let report = RouteReport::parse(request["report"].as_str().expect("report")).expect("report");
    let filters: Vec<String> = request["filter"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|f| f.as_str().expect("filter").to_owned())
                .collect()
        })
        .unwrap_or_default();
    let series = request["metric"].as_str().map(|_| {
        (
            parse_metric(request["metric"].as_str()).expect("metric"),
            SeriesInterval::parse(request["interval"].as_str()).expect("interval"),
        )
    });
    let route = report_route(&RouteForm {
        report,
        req: &req,
        filters: &filters,
        goal: request["goal_id"].is_string(),
        series,
    });
    let facts = facts_over(
        shift_days(req.period.from, -400).expect("date"),
        req.period.to,
    );
    let agg_floor = context_date(case, fixture, "agg_floor_date");
    let raw_floor = context_date(case, fixture, "raw_floor_date");
    let history = TimezoneHistory::from_switches(req.report_tz, []);
    let verdict = estimate_limits(
        &route,
        EstimateInputs {
            period: req.period,
            agg_floor,
            raw_floor,
            facts: &facts,
        },
        || {
            let (metric, interval) = series.expect("both sides only for a series here");
            let setup = SeriesSetup {
                req: &req,
                metric,
                interval,
                project_days: ProjectDays::new(&history, None),
                first_analytic_date: context_date(case, fixture, "first_analytic_date"),
                agg_floor,
                raw_floor,
                force_raw: timeseries_route(&req, &filters, metric, interval, false)
                    .series
                    .force_raw,
                goal: None,
            };
            series_limits(&setup, &facts)
        },
    )
    .unwrap_or_else(|_| panic!("{}: series boundary", case["id"]));
    range_estimate(report, &route, verdict).expect("a limit verdict")
}

#[test]
fn range_estimate_dto_cases() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/fixtures/dto/range-estimate.json"
    ))
    .expect("range-estimate.json");
    let cases = fixture["cases"].as_array().expect("cases");
    for case in cases {
        assert_eq!(
            estimate_case(&fixture, case),
            case["response"],
            "{}",
            case["id"]
        );
    }
    assert_eq!(cases.len(), 6);
}
