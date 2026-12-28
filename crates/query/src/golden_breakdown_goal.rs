//! Golden `getBreakdownReport` with `goal_id` (3-10 S4) from fixture JSON:
//! accepted inputs → raw F day per analytic date → rows with goal counts →
//! the whole `data` object (`breakdown` and `comparison`).
//!
//! The handler reads every day raw (consilium 3-10 Q3) and assembles the rows
//! with `breakdown_with_goal`; so does this harness.
//! Reports with `filter` (39 reports 10, 24) wait for filters (3-10 S9).

use crate::breakdown_goal::{
    BreakdownGoalDay, BreakdownGoalQuery, GoalBreakdownForm, GoalSideDays, breakdown_with_goal,
    fold_breakdown_goal_day, goal_side_reads,
};
use crate::compare::CompareMode;
use crate::comparison::{actual_interval, comparison_echo, comparison_interval};
use crate::gaps::interval_unavailable;
use crate::golden_goals::{as_numbers, goal_specs, merged_gaps, raw_event, reports, validated};
use crate::golden_inputs::input_events;
use crate::overview::comparison_side;
use crate::period::Period;
use crate::request::ReportRequest;
use crate::timeseries::DayBounds;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use metrilark_metrics::RawEvent;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Raw events of one environment by analytic date.
pub(crate) fn raw_days(golden: &Value, environment: &str) -> BTreeMap<NaiveDate, Vec<RawEvent>> {
    let tz_name = golden["project"]["timezone"].as_str().expect("timezone");
    let tz: Tz = tz_name.parse().expect("project timezone");
    let mut days: BTreeMap<NaiveDate, Vec<RawEvent>> = BTreeMap::new();
    for input in input_events(golden, tz)
        .iter()
        .filter(|i| i.environment == environment)
    {
        days.entry(input.analytic_date)
            .or_default()
            .push(raw_event(input, tz_name));
    }
    days
}

/// One side as the handler reads it: the days of `goal_side_reads`.
fn side(
    days: &BTreeMap<NaiveDate, Vec<RawEvent>>,
    req: &ReportRequest,
    period: Period,
    until: Option<DateTime<Utc>>,
    dimension: &str,
    spec: &crate::goal_rows::GoalSpec,
    unavailable: bool,
) -> GoalSideDays {
    let read: Vec<BreakdownGoalDay> = if unavailable {
        Vec::new()
    } else {
        // The fixtures of this harness have no timezone history: the
        // project's days are local days of its zone.
        goal_side_reads(req, DayBounds::Local(req.report_tz), period, until)
            .into_iter()
            .filter_map(|(date, window)| {
                let events = days.get(&date)?.clone();
                Some(
                    fold_breakdown_goal_day(events, dimension, window, &spec.key)
                        .expect("F visits cover the day"),
                )
            })
            .collect()
    };
    GoalSideDays {
        days: read,
        unavailable,
    }
}

fn produce(golden: &Value, report: &Value) -> Value {
    let request = &report["request"];
    let query = &request["query"];
    let dimension = request["path"]["dimension"].as_str().expect("dimension");
    let goal_id = query["goal_id"].as_str().expect("goal_id");
    let spec = goal_specs(golden)
        .into_iter()
        .find(|s| s.goal_id == goal_id)
        .expect("goal in project.goals");
    let environment = query["environment"].as_str().expect("environment");
    let limit = query["limit"].as_u64().unwrap_or(10) as u32;
    let req = validated(golden, report);
    let merged = merged_gaps(golden, environment);
    let days = raw_days(golden, environment);
    let first = golden["project"]["first_analytic_date"]
        .as_str()
        .map(|d| d.parse::<NaiveDate>().expect("first_analytic_date"));

    let current_interval =
        actual_interval(req.period, req.report_tz, None, req.now).expect("current interval");
    let unavailable = interval_unavailable(current_interval, &merged);
    let current = side(&days, &req, req.period, None, dimension, &spec, unavailable);

    let prev = comparison_side(req.period, req.report_tz, req.now, first, req.compare);
    let incomplete_baseline = prev.as_ref().is_some_and(|p| p.incomplete_baseline);
    let previous = match (&prev, req.compare) {
        (Some(p), CompareMode::PreviousPeriod) if !p.incomplete_baseline => {
            let interval = comparison_interval(Some(p), req.report_tz, req.now);
            let prev_unavailable = interval.is_some_and(|i| interval_unavailable(i, &merged));
            Some(side(
                &days,
                &req,
                p.period,
                p.until,
                dimension,
                &spec,
                prev_unavailable,
            ))
        }
        _ => None,
    };

    let breakdown = breakdown_with_goal(
        BreakdownGoalQuery {
            form: GoalBreakdownForm {
                dimension,
                goal: &spec.key,
                compare: req.compare,
                incomplete_baseline,
                matches_project_timezone: req.matches_project_timezone,
            },
            limit,
            search: query["search"].as_str(),
        },
        current,
        previous,
    );
    let mut data = json!({ "breakdown": breakdown });
    if let (Some(p), CompareMode::PreviousPeriod) = (&prev, req.compare) {
        data["comparison"] = comparison_echo(p);
    }
    data
}

/// Every breakdown with `goal_id` and without `filter` of a fixture.
pub(crate) fn assert_breakdowns_with_goal(file: &str, golden: &Value) -> usize {
    let cases: Vec<&Value> = reports(golden, "getBreakdownReport")
        .into_iter()
        .filter(|r| r["request"]["query"].get("goal_id").is_some())
        .filter(|r| r["request"]["query"].get("filter").is_none())
        .collect();
    for (index, report) in cases.iter().enumerate() {
        assert_eq!(
            as_numbers(&produce(golden, report)),
            as_numbers(&report["response"]["data"]),
            "{file} breakdown with goal {index}: data"
        );
    }
    cases.len()
}

#[test]
fn golden_26_breakdowns_with_goal_id_from_fixture() {
    // path × /Done: the null row (signups without URL) converts 1/1 through
    // /Done elsewhere in v1's day; server signups rank it but are not
    // `events`. path × server goal: goal_events 2 in the null row,
    // no_visitor_identity everywhere. entry_path × server goal: the server
    // events lie outside visits — their own (empty) entry path, a row of
    // zero counters ranked by 2 events. referrer_source with a comparison.
    // Staging referrer_source × /Done: a browser pageview without visitor is
    // a pageview of its own source's row (Google), not only its rank.
    let golden: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/fixtures/golden/26-goal-matching.json"
    ))
    .expect("golden 26");
    assert_eq!(assert_breakdowns_with_goal("26", &golden), 5);
}
