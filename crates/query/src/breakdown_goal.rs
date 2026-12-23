//! Breakdown rows with `goal_id` (3-10 S4, consilium 3-10 Q3).
//!
//! A row is the overview with `<dimension>:is:<v′>` plus the goal: its
//! counters are F's (`agg_dim` of the raw day, the same v′ identity as the
//! breakdown without a goal), and next to them per v′
//! - `goal_events` — goal events whose own v′ is the row (event dimensions),
//!   or that lie in a visit of the row (visit dimensions). An event outside
//!   any visit (server, browser without visitor) has its own value of a visit
//!   dimension (metrics.md «Realtime»: «у события без visitor — его
//!   собственный»), `entry_path` / `exit_path` none; F counts a browser one
//!   in the row's `pageviews` / `events`, a server one only ranks the value;
//! - the conversion numerator — the row's visitor-days with a browser goal
//!   event anywhere in the day.
//!
//! The row is always read raw: `agg_dim_daily` has no «dimension × goal»
//! cell (ADR-0006 §7).

use crate::breakdown::{
    BreakdownFold, DayDimRows, DimTotals, OTHER_VALUE, assemble_breakdown, fold_breakdown,
    search_matches,
};
use crate::budget::check_raw_budget;
use crate::compare::CompareMode;
use crate::compare::PreviousPeriod;
use crate::comparison::{comparison_error, period_dates};
use crate::dimensions::{DimensionScope, scope_of};
use crate::error::ReportReject;
use crate::goals::{
    GoalDimKey, GoalSide, VisitorsSide, metric_conversion,
    metric_conversion_not_available_for_other, metric_goal_events,
};
use crate::period::Period;
use crate::population::{DayCut, population_day_dim};
use crate::report_tz_goals::report_tz_analytic_dates;
use crate::request::ReportRequest;
use crate::routing::{
    DayFacts, PeriodPlan, comparison_raw_before_floor, estimated_all_days_raw_rows, plan_period,
};
use crate::timeseries::DayBounds;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::{PopulationFilter, PopulationWindow, RawEvent, Unfiltered, VisitRow};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Goal counts of one day keyed by v′ (`""` = null, `(other)` = daily tail).
pub type DayGoalRows = BTreeMap<String, GoalSide>;

/// One raw analytic day of a breakdown with a goal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BreakdownGoalDay {
    pub rows: DayDimRows,
    pub goals: DayGoalRows,
}

/// F's visits do not cover the browser events they were built from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisitMismatch;

/// The events of one raw analytic day a side counts: accepted in
/// `[from, before)`. `before` is a partial day's `until` cut; `from` and
/// `before` together are the side's interval in a foreign timezone, read by
/// report dates (metrics.md «Фактический интервал»). Identity (v′ and the
/// daily tail) always comes from the full day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AcceptedWindow {
    pub from: Option<DateTime<Utc>>,
    pub before: Option<DateTime<Utc>>,
}

impl AcceptedWindow {
    /// Events accepted before `cut` — a partial day of the project timezone.
    pub fn before(cut: Option<DateTime<Utc>>) -> Self {
        Self {
            from: None,
            before: cut,
        }
    }
}

/// The raw analytic days a side reads and the events it counts of each. In
/// the project timezone: the side's days, a partial one up to its cut. In a
/// foreign timezone: by report dates — every analytic day that can carry an
/// instant of the side's actual interval, windowed to that interval, as the
/// overview's goal cells are (`report_tz_goal_cells`).
pub fn goal_side_reads(
    req: &ReportRequest,
    bounds: DayBounds<'_>,
    period: Period,
    until: Option<DateTime<Utc>>,
) -> Vec<(NaiveDate, AcceptedWindow)> {
    if req.matches_project_timezone {
        return period_dates(period)
            .into_iter()
            .map(|date| {
                let cut = bounds.day_cut(date, until, req.now).cut;
                (date, AcceptedWindow::before(cut))
            })
            .collect();
    }
    let Some(interval) = bounds
        .actual_interval(period, until, req.now)
        .filter(|interval| interval.start < interval.end)
    else {
        return Vec::new();
    };
    let window = AcceptedWindow {
        from: Some(interval.start),
        before: Some(interval.end),
    };
    period_dates(report_tz_analytic_dates(period))
        .into_iter()
        .map(|date| (date, window))
        .collect()
}

/// F's ordering key (`compute::order_key`): visits are runs of it.
fn order_key(event: &RawEvent) -> (DateTime<Utc>, u16, &[u8]) {
    (
        event.accepted_at,
        event.batch_index,
        event.event_id.as_bytes(),
    )
}

/// Rows and goal counts of one raw analytic day: identity (v′ and the daily
/// tail) from the full day, counters and goal counts from the events in
/// `window` (metrics.md «Разбивки и дневной хвост»).
pub fn fold_breakdown_goal_day(
    events: Vec<RawEvent>,
    dimension: &str,
    window: AcceptedWindow,
    goal: &GoalDimKey,
) -> Result<BreakdownGoalDay, VisitMismatch> {
    fold_filtered_breakdown_goal_day(events, dimension, window, goal, &Unfiltered)
}

/// [`fold_breakdown_goal_day`] of the population `filter` accepts
/// (metrics.md «Фильтры»): the report population over F's visits of the day.
pub fn fold_filtered_breakdown_goal_day(
    events: Vec<RawEvent>,
    dimension: &str,
    window: AcceptedWindow,
    goal: &GoalDimKey,
    filter: &dyn PopulationFilter,
) -> Result<BreakdownGoalDay, VisitMismatch> {
    let cut = DayCut {
        before: window.before,
        window: PopulationWindow {
            from: window.from,
            before: window.before,
        },
    };
    let (rows, goals) = population_day_dim(&events, cut, filter, dimension, Some(goal));
    Ok(BreakdownGoalDay { rows, goals })
}

/// The browser events of each visit, in visit order: every visitor's events
/// (sorted as F orders them) split by the `events` count of its visits by
/// `visit_no`. Events and visits that do not tile each other are a
/// [`VisitMismatch`] (F's invariant broken: fail closed, never drop).
pub(crate) fn visit_runs<'e, 'v>(
    by_visitor: BTreeMap<u64, Vec<&'e RawEvent>>,
    visits: &'v [VisitRow],
) -> Result<Vec<(&'v VisitRow, Vec<&'e RawEvent>)>, VisitMismatch> {
    let mut visits_of: BTreeMap<u64, Vec<&VisitRow>> = BTreeMap::new();
    for visit in visits {
        visits_of.entry(visit.visitor_id).or_default().push(visit);
    }
    let mut runs = Vec::new();
    for (visitor, mut events) in by_visitor {
        events.sort_by(|a, b| order_key(a).cmp(&order_key(b)));
        let mut own = visits_of.remove(&visitor).unwrap_or_default();
        own.sort_by_key(|visit| visit.visit_no);
        let mut rest = events.as_slice();
        for visit in own {
            let count = visit.events as usize;
            if count > rest.len() {
                return Err(VisitMismatch);
            }
            let (inside, tail) = rest.split_at(count);
            runs.push((visit, inside.to_vec()));
            rest = tail;
        }
        if !rest.is_empty() {
            return Err(VisitMismatch);
        }
    }
    if !visits_of.is_empty() {
        return Err(VisitMismatch);
    }
    Ok(runs)
}

/// Period goal counts of the shown rows and of `(other)`, by the same rule
/// as `fold_breakdown`: a value not shown goes to `(other)` if `search`
/// admits it; the daily tail only without `search`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BreakdownGoalFold {
    pub rows: BTreeMap<String, GoalSide>,
    pub other: GoalSide,
}

pub fn fold_breakdown_goals(
    days: &[DayGoalRows],
    shown: &BTreeSet<&str>,
    search: Option<&str>,
) -> BreakdownGoalFold {
    let mut fold = BreakdownGoalFold::default();
    for day in days {
        for (value, side) in day {
            let target = if value == OTHER_VALUE {
                search.is_none().then_some(&mut fold.other)
            } else if shown.contains(value.as_str()) {
                Some(fold.rows.entry(value.clone()).or_default())
            } else if search.is_none_or(|q| search_matches(value, q)) {
                Some(&mut fold.other)
            } else {
                None
            };
            if let Some(target) = target {
                *target = add(*target, *side);
            }
        }
    }
    fold
}

fn add(a: GoalSide, b: GoalSide) -> GoalSide {
    GoalSide {
        goal_events: a.goal_events.saturating_add(b.goal_events),
        converted_visitor_days: a
            .converted_visitor_days
            .saturating_add(b.converted_visitor_days),
        unavailable: a.unavailable || b.unavailable,
    }
}

/// One side of the breakdown for the goal metrics.
#[derive(Debug, Clone, Copy)]
pub struct GoalBreakdownSide<'a> {
    pub rows: &'a BreakdownFold,
    pub goals: &'a BreakdownGoalFold,
    pub unavailable: bool,
}

/// How the goal metrics of the rows are compared and labelled.
#[derive(Debug, Clone, Copy)]
pub struct GoalBreakdownForm<'a> {
    pub dimension: &'a str,
    pub goal: &'a GoalDimKey,
    pub compare: CompareMode,
    pub incomplete_baseline: bool,
    pub matches_project_timezone: bool,
}

/// `data.breakdown` with `conversion_rate` and `goal_events` after the
/// counters of every row and of `(other)` (OpenAPI `BreakdownRow`).
pub fn with_goal_metrics(
    breakdown: Value,
    form: GoalBreakdownForm<'_>,
    current: GoalBreakdownSide<'_>,
    previous: Option<GoalBreakdownSide<'_>>,
) -> Value {
    let shown: BTreeSet<&str> = current.rows.rows.iter().map(|(v, _)| v.as_str()).collect();
    let rows = breakdown["rows"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    let value = row["value"].as_str().unwrap_or_default();
                    let metrics = row_goal_metrics(form, current, previous, value);
                    extended(row, metrics)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let other = match &breakdown["other"] {
        Value::Null => Value::Null,
        row => extended(row, other_goal_metrics(form, current, previous, &shown)),
    };
    let mut out = breakdown;
    out["rows"] = Value::Array(rows);
    out["other"] = other;
    out
}

fn extended(row: &Value, goal_metrics: [Value; 2]) -> Value {
    let mut metrics = row["metrics"].as_array().cloned().unwrap_or_default();
    metrics.extend(goal_metrics);
    json!({ "value": row["value"].clone(), "metrics": metrics })
}

fn visitors_of(totals: Option<DimTotals>, unavailable: bool) -> VisitorsSide {
    VisitorsSide {
        visitors: totals.map_or(0, |t| t.visitor_days),
        unavailable,
    }
}

fn row_goal_metrics(
    form: GoalBreakdownForm<'_>,
    current: GoalBreakdownSide<'_>,
    previous: Option<GoalBreakdownSide<'_>>,
    value: &str,
) -> [Value; 2] {
    let lookup = |side: GoalBreakdownSide<'_>| {
        let totals = side
            .rows
            .rows
            .iter()
            .find(|(v, _)| v == value)
            .map(|(_, t)| *t);
        let goal = GoalSide {
            unavailable: side.unavailable,
            ..side.goals.rows.get(value).copied().unwrap_or_default()
        };
        (goal, visitors_of(totals, side.unavailable))
    };
    let (goal, visitors) = lookup(current);
    let prev = previous.map(lookup);
    goal_metrics(form, goal, visitors, prev)
}

fn other_goal_metrics(
    form: GoalBreakdownForm<'_>,
    current: GoalBreakdownSide<'_>,
    previous: Option<GoalBreakdownSide<'_>>,
    shown: &BTreeSet<&str>,
) -> [Value; 2] {
    let current_goal = GoalSide {
        unavailable: current.unavailable,
        ..current.goals.other
    };
    let prev = previous.map(|side| {
        // The previous rows not shown now are part of `(other)`, as in
        // `assemble_breakdown`.
        let hidden = side
            .rows
            .rows
            .iter()
            .filter(|(v, _)| !shown.contains(v.as_str()))
            .map(|(_, t)| *t)
            .fold(
                side.rows.other.unwrap_or_default(),
                DimTotals::saturating_add,
            );
        (
            GoalSide {
                unavailable: side.unavailable,
                ..side.goals.other
            },
            visitors_of(Some(hidden), side.unavailable),
        )
    });
    if matches!(scope_of(form.dimension), Some(DimensionScope::Event)) {
        let events = metric_goal_events(
            current_goal,
            prev.map(|(goal, _)| goal),
            form.compare,
            form.incomplete_baseline,
        );
        let conversion = metric_conversion_not_available_for_other(
            current.unavailable,
            form.compare,
            form.incomplete_baseline,
        );
        return [conversion, events];
    }
    let visitors = visitors_of(current.rows.other, current.unavailable);
    goal_metrics(form, current_goal, visitors, prev)
}

fn goal_metrics(
    form: GoalBreakdownForm<'_>,
    goal: GoalSide,
    visitors: VisitorsSide,
    previous: Option<(GoalSide, VisitorsSide)>,
) -> [Value; 2] {
    let conversion = metric_conversion(
        form.goal.trusted_server,
        goal,
        previous.map(|(g, _)| g),
        visitors,
        previous.map(|(_, v)| v),
        form.compare,
        form.incomplete_baseline,
        form.matches_project_timezone,
    );
    let events = metric_goal_events(
        goal,
        previous.map(|(g, _)| g),
        form.compare,
        form.incomplete_baseline,
    );
    [conversion, events]
}

/// The previous side of a breakdown with a goal, or what stands for it.
#[derive(Debug, Clone, PartialEq)]
pub enum GoalPrevious {
    None,
    IncompleteBaseline(PreviousPeriod),
    /// The comparison's `errors[]` entry; the current side stays.
    Refused(Value),
    Read(PreviousPeriod, PeriodPlan),
}

/// The retention floors of the project.
#[derive(Debug, Clone, Copy, Default)]
pub struct Floors {
    pub agg: Option<NaiveDate>,
    pub raw: Option<NaiveDate>,
}

/// The comparison block and the raw budget over both sides, before the
/// first raw read (every day raw, ADR-0006 §7): `history_not_retained`,
/// then `raw_not_retained` of the previous side go to `errors[]`; the rows
/// of the current side and of a previous side that is read count against
/// one budget — 422 `range_too_large` for the requested period otherwise.
pub fn plan_goal_previous(
    req: &ReportRequest,
    current: (&PeriodPlan, &BTreeMap<NaiveDate, DayFacts>),
    previous: Option<(PreviousPeriod, &BTreeMap<NaiveDate, DayFacts>)>,
    floors: Floors,
) -> Result<GoalPrevious, ReportReject> {
    let current_rows = estimated_all_days_raw_rows(current.0, current.1);
    let (planned, previous_rows) = match (req.compare, previous) {
        (CompareMode::PreviousPeriod, Some((p, _))) if p.incomplete_baseline => {
            (GoalPrevious::IncompleteBaseline(p), 0)
        }
        (CompareMode::PreviousPeriod, Some((p, facts))) => {
            if floors.agg.is_some_and(|floor| p.period.from < floor) {
                let error = comparison_error(
                    "history_not_retained",
                    "Previous period starts before retained aggregates",
                );
                (GoalPrevious::Refused(error), 0)
            } else {
                let plan = plan_period(p.period, floors.raw, facts);
                // Every day is raw, so the day `until` cuts does not matter.
                if comparison_raw_before_floor(&plan, None, floors.raw, true, true) {
                    let error = comparison_error(
                        "raw_not_retained",
                        "Подробные данные прошлого периода уже удалены сроком хранения.",
                    );
                    (GoalPrevious::Refused(error), 0)
                } else {
                    let rows = estimated_all_days_raw_rows(&plan, facts);
                    (GoalPrevious::Read(p, plan), rows)
                }
            }
        }
        _ => (GoalPrevious::None, 0),
    };
    check_raw_budget(req.period, current_rows.saturating_add(previous_rows))?;
    Ok(planned)
}

/// Previous-side values kept for `row.previous` lookups, as without a goal.
const PREVIOUS_FOLD_CAP: usize = 1000;

/// One side's raw days; `unavailable` when its interval lies wholly in a gap.
#[derive(Debug, Clone, Default)]
pub struct GoalSideDays {
    pub days: Vec<BreakdownGoalDay>,
    pub unavailable: bool,
}

/// What the request asks of a breakdown with a goal.
#[derive(Debug, Clone, Copy)]
pub struct BreakdownGoalQuery<'a> {
    pub form: GoalBreakdownForm<'a>,
    pub limit: u32,
    pub search: Option<&'a str>,
}

struct FoldedSide {
    rows: BreakdownFold,
    goals: BreakdownGoalFold,
    unavailable: bool,
}

fn fold_side(
    side: GoalSideDays,
    limit: usize,
    search: Option<&str>,
    shown: Option<&BTreeSet<&str>>,
) -> FoldedSide {
    let (dims, goal_days): (Vec<DayDimRows>, Vec<DayGoalRows>) =
        side.days.into_iter().map(|d| (d.rows, d.goals)).unzip();
    let rows = fold_breakdown(&dims, limit, search);
    let goals = match shown {
        Some(shown) => fold_breakdown_goals(&goal_days, shown, search),
        None => {
            let own: BTreeSet<&str> = rows.rows.iter().map(|(v, _)| v.as_str()).collect();
            fold_breakdown_goals(&goal_days, &own, search)
        }
    };
    FoldedSide {
        rows,
        goals,
        unavailable: side.unavailable,
    }
}

/// `data.breakdown` with a goal: the current rows by `limit` and `search`;
/// the previous side over every value (as without a goal), its goals
/// attributed to the current rows; then the goal metrics of every row.
/// CPU-bound — the API calls it off the async workers.
pub fn breakdown_with_goal(
    query: BreakdownGoalQuery<'_>,
    current: GoalSideDays,
    previous: Option<GoalSideDays>,
) -> Value {
    let form = query.form;
    let current = fold_side(current, query.limit as usize, query.search, None);
    let shown: BTreeSet<&str> = current.rows.rows.iter().map(|(v, _)| v.as_str()).collect();
    let previous =
        previous.map(|side| fold_side(side, PREVIOUS_FOLD_CAP, query.search, Some(&shown)));
    let breakdown = assemble_breakdown(
        form.dimension,
        query.limit,
        &current.rows,
        previous.as_ref().map(|side| &side.rows),
        form.compare,
        form.incomplete_baseline,
        form.matches_project_timezone,
        current.unavailable,
        previous.as_ref().is_some_and(|side| side.unavailable),
    );
    with_goal_metrics(
        breakdown,
        form,
        GoalBreakdownSide {
            rows: &current.rows,
            goals: &current.goals,
            unavailable: current.unavailable,
        },
        previous.as_ref().map(|side| GoalBreakdownSide {
            rows: &side.rows,
            goals: &side.goals,
            unavailable: side.unavailable,
        }),
    )
}

#[cfg(test)]
#[path = "breakdown_goal_tests.rs"]
mod tests;
