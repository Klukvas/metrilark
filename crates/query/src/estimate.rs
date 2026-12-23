//! `getRangeEstimate` (3-10 S5, консилиум Q4): the limits a report would
//! hit, by the same route ([`crate::report_route`]) and the same budget
//! functions as the report itself.
//!
//! Priority as in `ReportError`: `history_not_retained`, then
//! `raw_not_retained` (raw path only), then `range_too_large` (raw path
//! only). `allowed_period` follows `ErrorDetails.allowed_period`; for
//! `raw_not_retained` the period is clipped to `raw_floor_date` and then to
//! the row budget of the clipped days.

use crate::error::ReportReject;
use crate::period::{Period, check_agg_floor};
use crate::report_route::{ReportRoute, RouteReport};
use crate::routing::DayFacts;
use crate::timeseries::{SeriesError, SeriesSetup};
use chrono::NaiveDate;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// What the estimate knows besides the route: the period, the retention
/// floors and the `agg_day` markers of the main period's days.
#[derive(Debug, Clone, Copy)]
pub struct EstimateInputs<'a> {
    pub period: Period,
    pub agg_floor: Option<NaiveDate>,
    pub raw_floor: Option<NaiveDate>,
    pub facts: &'a BTreeMap<NaiveDate, DayFacts>,
}

/// The verdict of a report's limits (the inner `Result`).
///
/// `both_sides` runs the report's own planner of a two-sided raw budget
/// (`SeriesSetup::plan`, `plan_goal_previous`); it is called only when the
/// route has [`ReportRoute::budget_both_sides`] and every earlier limit
/// passed, as in the report. Its outer error (a planner failure that is
/// not a limit) is returned as is.
pub fn estimate_limits<E>(
    route: &ReportRoute,
    inputs: EstimateInputs<'_>,
    both_sides: impl FnOnce() -> Result<Result<(), ReportReject>, E>,
) -> Result<Result<(), ReportReject>, E> {
    let verdict = single_side_limits(route, inputs);
    if verdict.is_err() || !route.budget_both_sides {
        return Ok(verdict);
    }
    both_sides()
}

fn single_side_limits(route: &ReportRoute, inputs: EstimateInputs<'_>) -> Result<(), ReportReject> {
    let EstimateInputs {
        period,
        agg_floor,
        raw_floor,
        facts,
    } = inputs;
    check_agg_floor(period, agg_floor)?;
    route.check_raw_limits(period, raw_floor, facts)
}

/// The `RangeEstimate` object of a verdict. A reject that is not a limit
/// (validation, unavailable) is the caller's error, not an estimate.
pub fn range_estimate(
    report: RouteReport,
    route: &ReportRoute,
    verdict: Result<(), ReportReject>,
) -> Result<Value, ReportReject> {
    let route_name = if route.raw_path { "raw" } else { "aggregates" };
    let mut estimate = json!({
        "report": report.as_str(),
        "route": route_name,
        "allowed": verdict.is_ok(),
    });
    let Err(reject) = verdict else {
        return Ok(estimate);
    };
    if !matches!(reject, ReportReject::Limit { .. }) {
        return Err(reject);
    }
    estimate["limit_reason"] = json!(reject.code());
    if let Some(allowed) = reject
        .details()
        .and_then(|d| d.get("allowed_period").cloned())
    {
        estimate["allowed_period"] = allowed;
    }
    Ok(estimate)
}

/// The two-sided budget of a series: its own planner, as the report runs it.
pub fn series_limits(
    setup: &SeriesSetup<'_>,
    facts: &BTreeMap<NaiveDate, DayFacts>,
) -> Result<Result<(), ReportReject>, SeriesError> {
    match setup.plan(setup.previous_period(), facts) {
        Ok(_) => Ok(Ok(())),
        Err(SeriesError::Reject(reject)) => Ok(Err(reject)),
        Err(error) => Err(error),
    }
}
