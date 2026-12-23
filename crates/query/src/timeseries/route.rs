//! Which days of a series read raw (консилиум 3-10 Q1, ADR-0006 §7): the
//! part of [`super::SeriesSetup`] known from the request alone, so that
//! `getRangeEstimate` decides the route of a series with the same rule.

use super::grid::SeriesInterval;

/// Which raw days give the unique visitors and goal counts of a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowDays {
    /// No window counts.
    None,
    /// The point's own analytic day (project timezone).
    PointDay,
    /// Every read day: a foreign hour can span two analytic days.
    EveryDay,
}

/// The request form of a series that decides its day sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeriesRoute {
    pub metric: &'static str,
    pub interval: SeriesInterval,
    pub has_goal: bool,
    pub matches_project_timezone: bool,
    /// Every day of both sides is read raw (filters, ADR-0006 §7).
    pub force_raw: bool,
}

impl SeriesRoute {
    /// Whether goal counts are read. A foreign-timezone `conversion_rate`
    /// is null at every point (`timezone_differs_from_project`), so
    /// nothing is read for it.
    pub fn counts_goal(&self) -> bool {
        let null_everywhere = self.metric == "conversion_rate" && !self.matches_project_timezone;
        self.has_goal && !null_everywhere
    }

    /// Hourly visitors (project timezone) and hourly goal counts are unique
    /// per window or by event, and only raw has them (консилиум 3-10 Q1).
    pub(crate) fn window_days(&self) -> WindowDays {
        if self.interval != SeriesInterval::Hour {
            return WindowDays::None;
        }
        match (self.counts_goal(), self.matches_project_timezone) {
            (true, false) => WindowDays::EveryDay,
            (true, true) => WindowDays::PointDay,
            (false, true) if self.metric == "visitors" => WindowDays::PointDay,
            (false, _) => WindowDays::None,
        }
    }

    /// Every day of both sides is read raw: filters (ADR-0006 §7), hourly
    /// visitors or an hourly goal.
    pub fn reads_all_raw(&self) -> bool {
        self.force_raw || self.window_days() != WindowDays::None
    }

    /// A daily goal series in a foreign timezone: goal cells by the
    /// report's dates, which only raw has (3-05 `DaySourceRule::goal_cells`).
    pub fn goal_by_report_dates(&self) -> bool {
        self.counts_goal()
            && !self.matches_project_timezone
            && self.interval != SeriesInterval::Hour
    }

    /// The series reads raw for past days: decides `raw_not_retained`, the
    /// raw budget and `report_class` raw.
    pub fn raw_path(&self) -> bool {
        self.reads_all_raw() || self.goal_by_report_dates()
    }
}
