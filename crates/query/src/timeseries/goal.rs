//! Goal series (3-10 S3): `conversion_rate` and `goal_events` of one goal
//! per point.
//!
//! Every count comes from the 3-05 goal cells (`fold_goal_side`): per
//! analytic day from `agg_dim_daily` or F of the raw day — the same source
//! as the day's visitors denominator — per report date in a foreign
//! timezone, and per point window for hours, where F over the window's
//! events makes the converted visitors unique within the hour.

use crate::compare::CompareMode;
use crate::gaps::Interval;
use crate::goals::{
    GoalDimCell, GoalDimKey, GoalSide, VisitorsSide, fold_goal_side, metric_conversion,
    metric_goal_events,
};
use crate::report_tz_goals::{ReportDayEvents, report_tz_goal_cells};
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::AggDimRow;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Goal counts a side has read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum GoalReadings {
    /// Not a goal series.
    #[default]
    None,
    /// Per date: analytic dates in the project timezone, report dates in a
    /// foreign one.
    Dates(BTreeMap<NaiveDate, GoalSide>),
    /// Per point window (hourly points).
    Windows(BTreeMap<(DateTime<Utc>, DateTime<Utc>), GoalSide>),
}

fn add(sum: GoalSide, side: GoalSide) -> GoalSide {
    GoalSide {
        goal_events: sum.goal_events.saturating_add(side.goal_events),
        converted_visitor_days: sum
            .converted_visitor_days
            .saturating_add(side.converted_visitor_days),
        unavailable: false,
    }
}

impl GoalReadings {
    /// Counts of one point: its dates, or its window.
    pub fn side(&self, dates: (NaiveDate, NaiveDate), span: Interval) -> GoalSide {
        let (first_day, next_day) = dates;
        match self {
            Self::None => GoalSide::default(),
            Self::Dates(days) if first_day < next_day => days
                .range(first_day..next_day)
                .fold(GoalSide::default(), |sum, (_, day)| add(sum, *day)),
            Self::Dates(_) => GoalSide::default(),
            Self::Windows(windows) => windows
                .get(&(span.start, span.end))
                .copied()
                .unwrap_or_default(),
        }
    }

    /// Readings summed over days: a foreign-timezone hour can span two
    /// analytic days, and its `goal_events` add up (its conversion is null).
    pub fn windows_of<'a>(
        days: impl IntoIterator<Item = &'a BTreeMap<(DateTime<Utc>, DateTime<Utc>), GoalSide>>,
    ) -> Self {
        let mut sum: BTreeMap<(DateTime<Utc>, DateTime<Utc>), GoalSide> = BTreeMap::new();
        for windows in days {
            for (window, side) in windows {
                let entry = sum.entry(*window).or_default();
                *entry = add(*entry, *side);
            }
        }
        Self::Windows(sum)
    }
}

/// The goal's counts over cells of one date (`agg_dim_daily` rows, raw
/// cells or report-date cells).
pub fn date_goal(cells: &[GoalDimCell], key: &GoalDimKey, date: NaiveDate) -> GoalSide {
    fold_goal_side(cells, key, &[date], false)
}

/// Goal counts per report date (daily points in a foreign timezone) from
/// the 3-05 report-date groups.
pub fn report_date_goals(groups: &[ReportDayEvents], key: &GoalDimKey) -> GoalReadings {
    let cells = report_tz_goal_cells(groups, key.dimension);
    let dates: BTreeSet<NaiveDate> = cells.iter().map(|cell| cell.analytic_date).collect();
    GoalReadings::Dates(
        dates
            .into_iter()
            .map(|date| (date, date_goal(&cells, key, date)))
            .collect(),
    )
}

impl From<&AggDimRow> for GoalDimCell {
    fn from(row: &AggDimRow) -> Self {
        Self {
            analytic_date: row.analytic_date,
            source_class: row.source_class.as_str().to_string(),
            value: row.value.clone(),
            events: row.events,
            pageviews: row.pageviews,
            visitor_days: row.visitor_days,
            pageview_visitor_days: row.pageview_visitor_days,
        }
    }
}

/// The goal's counts in F's dimension rows of one day or window.
pub fn built_goal(rows: &[AggDimRow], key: &GoalDimKey) -> GoalSide {
    let cells: Vec<GoalDimCell> = rows
        .iter()
        .filter(|row| row.dimension == key.dimension)
        .map(GoalDimCell::from)
        .collect();
    let dates: Vec<NaiveDate> = cells.iter().map(|cell| cell.analytic_date).collect();
    fold_goal_side(&cells, key, &dates, false)
}

/// A point's goal counts with its visitors denominator, both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointGoal {
    pub trusted_server: bool,
    pub current: GoalSide,
    pub visitors: VisitorsSide,
    pub previous: Option<(GoalSide, VisitorsSide)>,
}

/// The point's metric object, by the goals row rules (3-05): the same
/// numerator, denominator and null reasons as `getGoalsReport`.
pub fn goal_point_metric(
    metric: &str,
    goal: PointGoal,
    compare: CompareMode,
    incomplete_baseline: bool,
    matches_project_timezone: bool,
) -> Value {
    let previous = goal.previous.map(|(side, _)| side);
    if metric == "goal_events" {
        return metric_goal_events(goal.current, previous, compare, incomplete_baseline);
    }
    metric_conversion(
        goal.trusted_server,
        goal.current,
        previous,
        goal.visitors,
        goal.previous.map(|(_, visitors)| visitors),
        compare,
        incomplete_baseline,
        matches_project_timezone,
    )
}
