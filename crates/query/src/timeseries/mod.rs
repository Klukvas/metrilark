//! `getTimeseriesReport` (metrics.md «Временные ряды»; ticket 3-10).
//!
//! The handler routes the days (`reads`), reads them, and this module lays
//! the points (`grid`, hours included) and gives each point and its paired
//! point their values (`points`) and a goal series its goal counts
//! (`goal`).

mod filtered;
mod goal;
mod grid;
mod hours;
mod points;
mod reads;
mod route;
mod series;

#[cfg(test)]
mod floor_tests;
#[cfg(test)]
mod goal_tests;
#[cfg(test)]
mod hour_tests;
#[cfg(test)]
mod tests;

pub use filtered::fold_filtered_raw_day;
pub use goal::{
    GoalReadings, PointGoal, built_goal, date_goal, goal_point_metric, report_date_goals,
};
pub use grid::{
    DayBounds, GridPoint, HOUR_MAX_DAYS, HourSlot, PairedPoint, ProjectDays, SeriesInterval,
    series_grid,
};
pub use hours::{DayWindow, reaching};
pub use points::{
    METRIC_KEYS, PairedShift, PointValues, PointWindow, SeriesComparison, SideReadings,
    assemble_timeseries, is_goal_metric, parse_metric, point_values, point_windows, with_goals,
};
pub use reads::{
    DayFold, DayRead, ReadingsShape, day_fold, fold_raw_day, goal_readings, reads_raw_before,
    side_readings, side_reads,
};
pub use route::SeriesRoute;
pub use series::{
    BuiltSeries, PreviousSide, SeriesError, SeriesGoals, SeriesPlan, SeriesSetup, SeriesSide,
    SideKind,
};
