//! A raw analytic day read through the report population (metrics.md
//! «Фильтры», «Разбивки и дневной хвост»): the shapes the reports fold —
//! breakdown rows by v′, KPI totals, goal cells, series buckets and the
//! funnel's visitor-days — with a filter or none.

use crate::breakdown::{DayDimRows, DimTotals};
use crate::goals::{GoalDimCell, GoalDimKey, GoalSide};
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::{
    DayPopulation, DayTotals, GoalMatch, PopulationCell, PopulationFilter, PopulationGoal,
    PopulationRows, PopulationWindow, RawEvent, RowRule,
};
use std::collections::{BTreeMap, BTreeSet};

/// The part of a raw day a side counts: events accepted before `before`
/// (the side's cut, `until` / `now`) and, in a foreign timezone, inside the
/// side's interval.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DayCut {
    pub before: Option<DateTime<Utc>>,
    pub window: PopulationWindow,
}

impl DayCut {
    /// A day of the project timezone, cut at `before` when partial.
    pub fn project_day(before: Option<DateTime<Utc>>) -> Self {
        Self {
            before,
            window: PopulationWindow::default(),
        }
    }

    /// A day read by report dates: the interval `[from, before)`.
    pub fn interval(from: DateTime<Utc>, before: DateTime<Utc>) -> Self {
        Self {
            before: Some(before),
            window: PopulationWindow {
                from: Some(from),
                before: Some(before),
            },
        }
    }
}

/// A row's counters as the breakdown folds them; server events only rank
/// the value ([`DimTotals::of_class`]).
pub fn dim_totals(cell: &PopulationCell) -> DimTotals {
    DimTotals {
        events: cell.events,
        pageviews: cell.pageviews,
        visits: cell.visits,
        visit_pageviews: cell.visit_pageviews,
        bounces: cell.bounces,
        duration_us: cell.duration_us,
        visitor_days: cell.visitors,
        engaged_ms: cell.engagement.ms,
        engaged_pageviews: cell.engagement.pageviews,
        rank_only_events: cell.server_events,
    }
}

fn day_dim_rows(rows: &PopulationRows) -> DayDimRows {
    let mut out = DayDimRows::default();
    for (value, cell) in &rows.cells {
        out.push(value.clone(), dim_totals(cell));
    }
    if rows.has_tail {
        out.mark_daily_other();
    }
    out
}

fn goal_side(goal: &GoalDimKey, count: PopulationGoal) -> GoalSide {
    GoalSide {
        goal_events: count.goal_events,
        // A server goal has no visitor-days (metrics.md «Цели»).
        converted_visitor_days: if goal.trusted_server {
            0
        } else {
            count.converted
        },
        unavailable: false,
    }
}

/// One raw day's breakdown rows by v′ of `dimension`, with the goal's
/// counts by row when asked.
pub fn population_day_dim(
    events: &[RawEvent],
    cut: DayCut,
    filter: &dyn PopulationFilter,
    dimension: &str,
    goal: Option<&GoalDimKey>,
) -> (DayDimRows, BTreeMap<String, GoalSide>) {
    let population = DayPopulation::new(events, cut.before, filter);
    let rows = population.rows_by(dimension);
    let matcher = goal.map(|goal| move |e: &RawEvent| goal.counts_event(e));
    let goals: Vec<GoalMatch<'_>> = matcher.iter().map(|m| m as GoalMatch<'_>).collect();
    let folded = population.fold(cut.window, &rows, &goals);
    let goal_rows = goal
        .map(|goal| {
            folded
                .goals
                .iter()
                .map(|(value, counts)| (value.clone(), goal_side(goal, counts[0])))
                .collect()
        })
        .unwrap_or_default();
    (day_dim_rows(&folded), goal_rows)
}

/// One raw day's KPI totals and goal cells. A goal cell holds the goal's
/// counts in the counter it reads (`pageviews` for a page goal), dated
/// `cell_date` — a date of the side's period.
pub fn population_day_side(
    events: &[RawEvent],
    cut: DayCut,
    filter: &dyn PopulationFilter,
    goals: &[GoalDimKey],
    cell_date: NaiveDate,
) -> (DayTotals, Vec<GoalDimCell>) {
    let population = DayPopulation::new(events, cut.before, filter);
    let unique = unique_goals(goals);
    let matchers: Vec<_> = unique
        .iter()
        .map(|goal| move |e: &RawEvent| goal.counts_event(e))
        .collect();
    let goal_refs: Vec<GoalMatch<'_>> = matchers.iter().map(|m| m as GoalMatch<'_>).collect();
    let folded = population.fold(cut.window, &RowRule::one(), &goal_refs);
    let totals = folded
        .cells
        .get("")
        .map(PopulationCell::totals)
        .unwrap_or_default();
    let counts = folded.goals.get("").cloned().unwrap_or_default();
    let cells = unique
        .iter()
        .zip(counts)
        .map(|(goal, count)| {
            let side = goal_side(goal, count);
            GoalDimCell {
                analytic_date: cell_date,
                source_class: goal.source_class.to_owned(),
                value: goal.value.clone(),
                events: if goal.pageview { 0 } else { side.goal_events },
                pageviews: if goal.pageview { side.goal_events } else { 0 },
                visitor_days: if goal.pageview {
                    0
                } else {
                    side.converted_visitor_days
                },
                pageview_visitor_days: if goal.pageview {
                    side.converted_visitor_days
                } else {
                    0
                },
            }
        })
        .collect();
    (totals, cells)
}

/// Goals with one cell each: `fold_goal_side` sums every cell of a key.
fn unique_goals(goals: &[GoalDimKey]) -> Vec<GoalDimKey> {
    let mut out: Vec<GoalDimKey> = Vec::new();
    for goal in goals {
        if !out.contains(goal) {
            out.push(goal.clone());
        }
    }
    out
}

/// One raw day of a series: the day's totals and goal, its 15-minute
/// buckets (no visitors, as `agg_15m`) and every window's visitors and goal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PopulationSeriesDay {
    pub totals: DayTotals,
    pub goal: GoalSide,
    pub buckets: BTreeMap<DateTime<Utc>, DayTotals>,
    pub windows: Vec<(DayTotals, GoalSide)>,
}

/// A series' raw day under `filter`; `windows` are `[start, end)` intervals.
pub fn population_series_day(
    events: &[RawEvent],
    before: Option<DateTime<Utc>>,
    filter: &dyn PopulationFilter,
    windows: &[(DateTime<Utc>, DateTime<Utc>)],
    goal: Option<&GoalDimKey>,
) -> PopulationSeriesDay {
    let population = DayPopulation::new(events, before, filter);
    let matcher = goal.map(|goal| move |e: &RawEvent| goal.counts_event(e));
    let goals: Vec<GoalMatch<'_>> = matcher.iter().map(|m| m as GoalMatch<'_>).collect();
    let read = |window: PopulationWindow| {
        let folded = population.fold(window, &RowRule::one(), &goals);
        let totals = folded
            .cells
            .get("")
            .map(PopulationCell::totals)
            .unwrap_or_default();
        let goal_side = match (goal, folded.goals.get("")) {
            (Some(goal), Some(counts)) => goal_side(goal, counts[0]),
            _ => GoalSide::default(),
        };
        (totals, goal_side)
    };
    let (totals, day_goal) = read(PopulationWindow::default());
    PopulationSeriesDay {
        totals,
        goal: day_goal,
        buckets: population
            .buckets()
            .into_iter()
            .map(|(at, cell)| (at, cell.totals()))
            .collect(),
        windows: windows
            .iter()
            .map(|(from, before)| {
                read(PopulationWindow {
                    from: Some(*from),
                    before: Some(*before),
                })
            })
            .collect(),
    }
}

/// Visitors of the day's accepted visitor-days (the funnel's population).
pub fn population_visitors(
    events: &[RawEvent],
    before: Option<DateTime<Utc>>,
    filter: &dyn PopulationFilter,
) -> BTreeSet<u64> {
    DayPopulation::new(events, before, filter).accepted_visitors(PopulationWindow::default())
}

#[cfg(test)]
#[path = "population_tests.rs"]
mod tests;
