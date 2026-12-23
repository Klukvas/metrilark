//! One series from its day reads: the pure part of `getTimeseriesReport`
//! (3-10 S1), shared by the handler and the golden harness so that both
//! lay the same sides, comparison and points.
//!
//! The handler runs [`SeriesSetup::previous_period`] →
//! [`SeriesSetup::fact_dates`] → (ClickHouse markers) →
//! [`SeriesSetup::plan`] → (ClickHouse reads of the planned days) →
//! [`SeriesSetup::build`].

use super::goal::GoalReadings;
use super::grid::{DayBounds, ProjectDays, SeriesInterval, series_grid};
use super::hours::{DayWindow, DayWindows, hour_totals, reaching};
use super::points::{
    PairedShift, PointWindow, SeriesComparison, SideReadings, assemble_timeseries, point_values,
    point_windows, with_goals,
};
use super::reads::{
    DayFold, DayRead, ReadingsShape, goal_readings, reads_raw_before, side_readings, side_reads,
};
use super::route::{SeriesRoute, WindowDays};
use crate::budget::check_raw_budget;
use crate::compare::{CompareMode, PreviousPeriod};
use crate::comparison::{comparison_echo, comparison_error, period_dates};
use crate::error::ReportReject;
use crate::freshness::Freshness;
use crate::gaps::{DataGap, GapReason, Interval, select_for_report};
use crate::goals::GoalDimKey;
use crate::period::{Period, shift_days};
use crate::request::ReportRequest;
use crate::routing::{DayFacts, PeriodPlan, estimated_all_days_raw_rows, plan_period};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Analytic days of the project around a foreign report date: offsets of
/// two zones differ by at most 26 h, so ±2 days hold every event of it.
const FOREIGN_DAY_MARGIN: i64 = 2;

/// What a series is built from, besides ClickHouse.
#[derive(Debug, Clone, Copy)]
pub struct SeriesSetup<'a> {
    pub req: &'a ReportRequest,
    pub metric: &'static str,
    pub interval: SeriesInterval,
    pub project_days: ProjectDays<'a>,
    pub first_analytic_date: Option<NaiveDate>,
    pub agg_floor: Option<NaiveDate>,
    pub raw_floor: Option<NaiveDate>,
    /// Every day of both sides is read raw (filters, ADR-0006 §7).
    pub force_raw: bool,
    /// The goal of a `conversion_rate` / `goal_events` series.
    pub goal: Option<&'a GoalDimKey>,
}

/// Goal counts of both sides of a goal series.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeriesGoals {
    pub current: GoalReadings,
    pub previous: Option<GoalReadings>,
}

/// Which side of a series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideKind {
    Current,
    Previous,
}

/// One side: its actual interval and its day reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesSide {
    pub span: Interval,
    pub reads: Vec<(NaiveDate, DayRead)>,
}

/// The previous side of `compare=previous_period`.
#[derive(Debug, Clone, PartialEq)]
pub enum PreviousSide {
    None,
    /// Earlier than the first analytic day: echoed, not read.
    IncompleteBaseline(PreviousPeriod),
    /// The comparison block of `errors[]` instead of the comparison.
    Refused(Value),
    Read(PreviousPeriod, SeriesSide),
}

/// Which days each side reads.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesPlan {
    pub current: SeriesSide,
    pub previous: PreviousSide,
    legacy_days: Vec<NaiveDate>,
    windows: Vec<PointWindow>,
    window_days: WindowDays,
    /// Hourly days in the project timezone before the timezone floor.
    pre_floor: BTreeSet<NaiveDate>,
}

impl SeriesPlan {
    /// The previous side's reads when it is read.
    pub fn previous_side(&self) -> Option<&SeriesSide> {
        match &self.previous {
            PreviousSide::Read(_, side) => Some(side),
            _ => None,
        }
    }

    /// A side's reads, when the side is read.
    pub fn side(&self, kind: SideKind) -> Option<&SeriesSide> {
        match kind {
            SideKind::Current => Some(&self.current),
            SideKind::Previous => self.previous_side(),
        }
    }

    /// Point windows of a side by the analytic date of their point (the
    /// paired day for the previous side), in grid order.
    fn point_windows_of(&self, kind: SideKind) -> DayWindows {
        let mut by_day = DayWindows::new();
        for window in &self.windows {
            let picked = match kind {
                SideKind::Current => Some((window.point.first_day, window.current)),
                SideKind::Previous => window.paired.map(|(paired, span)| (paired.first_day, span)),
            };
            if let Some((day, span)) = picked {
                by_day.entry(day).or_default().push(span);
            }
        }
        by_day
    }

    /// Windows whose unique visitors and goal counts a raw day of the side
    /// must give (hourly points), by analytic date.
    pub fn fold_windows(&self, kind: SideKind) -> BTreeMap<NaiveDate, Vec<DayWindow>> {
        let by_day = self.point_windows_of(kind);
        match self.window_days {
            WindowDays::None => BTreeMap::new(),
            WindowDays::PointDay => by_day
                .into_iter()
                .map(|(day, windows)| {
                    let reach = reaching(&windows, self.pre_floor.contains(&day));
                    (day, reach)
                })
                .collect(),
            WindowDays::EveryDay => {
                let all: Vec<DayWindow> = by_day
                    .into_values()
                    .flatten()
                    .map(|key| DayWindow { key, reach: key })
                    .collect();
                self.side(kind)
                    .map(|side| {
                        side.reads
                            .iter()
                            .map(|(date, _)| (*date, all.clone()))
                            .collect()
                    })
                    .unwrap_or_default()
            }
        }
    }
}

/// Why a series is not built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeriesError {
    Reject(ReportReject),
    /// A boundary does not exist (date overflow): an internal error.
    Boundary,
}

/// What the envelope takes from a built series.
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltSeries {
    pub timeseries: Value,
    pub comparison: Option<Value>,
    pub compare_error: Option<Value>,
    pub freshness: Freshness,
    pub legacy_days: Vec<NaiveDate>,
    pub data_gaps: Vec<DataGap>,
}

impl<'a> SeriesSetup<'a> {
    pub fn bounds(&self) -> DayBounds<'a> {
        if self.req.matches_project_timezone {
            DayBounds::Project(self.project_days)
        } else {
            DayBounds::Local(self.req.report_tz)
        }
    }

    /// The request form that decides the series' day sources.
    pub fn route(&self) -> SeriesRoute {
        SeriesRoute {
            metric: self.metric,
            interval: self.interval,
            has_goal: self.goal.is_some(),
            matches_project_timezone: self.req.matches_project_timezone,
            force_raw: self.force_raw,
        }
    }

    /// The goal whose counts the series reads ([`SeriesRoute::counts_goal`]).
    fn counted_goal(&self) -> Option<&'a GoalDimKey> {
        self.goal.filter(|_| self.route().counts_goal())
    }

    fn window_days(&self) -> WindowDays {
        self.route().window_days()
    }

    /// The goal a raw day folds its counts for.
    pub fn fold_goal(&self) -> Option<&'a GoalDimKey> {
        self.counted_goal()
    }

    /// Every day of both sides is read raw ([`SeriesRoute::reads_all_raw`]).
    pub fn reads_all_raw(&self) -> bool {
        self.route().reads_all_raw()
    }

    /// A daily goal series in a foreign timezone
    /// ([`SeriesRoute::goal_by_report_dates`]).
    pub fn goal_by_report_dates(&self) -> bool {
        self.route().goal_by_report_dates()
    }

    /// The series reads raw for past days ([`SeriesRoute::raw_path`]).
    pub fn raw_path(&self) -> bool {
        self.route().raw_path()
    }

    /// Goal readings of a side's day folds; `None` when the goal is not
    /// read from them (no goal, or by report dates).
    pub fn goal_readings(&self, folds: &BTreeMap<NaiveDate, DayFold>) -> GoalReadings {
        if self.counted_goal().is_none() || self.goal_by_report_dates() {
            return GoalReadings::None;
        }
        goal_readings(self.interval == SeriesInterval::Hour, folds)
    }

    /// How day folds become readings.
    pub fn shape(&self) -> ReadingsShape {
        match (self.req.matches_project_timezone, self.interval) {
            (false, _) => ReadingsShape::Buckets,
            (true, SeriesInterval::Hour) => ReadingsShape::Hours,
            (true, _) => ReadingsShape::Days,
        }
    }

    /// Readings of a side from its day folds.
    pub fn readings(
        &self,
        plan: &SeriesPlan,
        kind: SideKind,
        folds: BTreeMap<NaiveDate, DayFold>,
    ) -> SideReadings {
        let side_end = plan.side(kind).map_or(self.req.now, |side| side.span.end);
        match self.shape() {
            ReadingsShape::Days => side_readings(true, folds, side_end),
            ReadingsShape::Buckets => side_readings(false, folds, side_end),
            ReadingsShape::Hours => SideReadings::Hours(hour_totals(
                &plan.point_windows_of(kind),
                |day| plan.pre_floor.contains(&day),
                folds,
            )),
        }
    }

    /// The previous period on the series' day boundaries, when compared.
    pub fn previous_period(&self) -> Option<PreviousPeriod> {
        if self.req.compare != CompareMode::PreviousPeriod {
            return None;
        }
        self.bounds()
            .previous_period(self.req.period, self.req.now, self.first_analytic_date)
    }

    /// Why the previous side is not read, known before any ClickHouse read:
    /// aggregates gone (`history_not_retained`), or a paired «today» before
    /// the timezone floor — its cut `until` needs that day's start in a zone
    /// the control plane no longer keeps, so it goes to `errors[]` with the
    /// same code rather than a guessed cut.
    pub fn previous_refusal(&self, previous: &PreviousPeriod) -> Option<Value> {
        self.bounds().previous_history_refusal(
            previous,
            self.req.period,
            self.req.now,
            self.agg_floor,
        )
    }

    /// The paired «today» is read raw up to `until` (`report_class` raw).
    pub fn reads_paired_today(&self, previous: Option<&PreviousPeriod>) -> bool {
        previous.is_some_and(|p| p.until.is_some() && self.previous_refusal(p).is_none())
    }

    /// Analytic dates a side reads: the period itself in the project
    /// timezone, with a margin around it elsewhere.
    fn side_dates(&self, period: Period) -> Option<Period> {
        if self.req.matches_project_timezone {
            return Some(period);
        }
        Some(Period {
            from: shift_days(period.from, -FOREIGN_DAY_MARGIN)?,
            to: shift_days(period.to, FOREIGN_DAY_MARGIN)?,
        })
    }

    /// Analytic dates whose markers the plan needs (both sides).
    pub fn fact_dates(&self, previous: Option<&PreviousPeriod>) -> Option<Period> {
        let from = previous.map_or(self.req.period.from, |p| p.period.from);
        self.side_dates(Period {
            from,
            to: self.req.period.to,
        })
    }

    fn side(
        &self,
        period: Period,
        end: DateTime<Utc>,
        facts: &BTreeMap<NaiveDate, DayFacts>,
    ) -> Option<(SeriesSide, PeriodPlan)> {
        let bounds = self.bounds();
        let span = Interval {
            start: bounds.day_start(period.from)?,
            end: bounds.day_end(period.to)?.min(end),
        };
        let plan = plan_period(self.side_dates(period)?, self.raw_floor, facts);
        let reads = side_reads(&plan, self.project_days, span, self.reads_all_raw(), false)?;
        Some((SeriesSide { span, reads }, plan))
    }

    /// Day reads of both sides, the raw budget over both (`force_raw`), and
    /// the previous side's `errors[]` block: aggregates or the timezone
    /// history gone, then raw gone for a day it would read raw.
    pub fn plan(
        &self,
        previous: Option<PreviousPeriod>,
        facts: &BTreeMap<NaiveDate, DayFacts>,
    ) -> Result<SeriesPlan, SeriesError> {
        let req = self.req;
        let (current, current_plan) = self
            .side(req.period, req.now, facts)
            .ok_or(SeriesError::Boundary)?;
        let mut raw_rows = estimated_all_days_raw_rows(&current_plan, facts);
        let previous = match previous {
            None => PreviousSide::None,
            Some(p) if p.incomplete_baseline => PreviousSide::IncompleteBaseline(p),
            Some(p) => match self.previous_refusal(&p) {
                Some(error) => PreviousSide::Refused(error),
                None => {
                    let (side, plan) = self
                        .side(p.period, p.until.unwrap_or(req.now), facts)
                        .ok_or(SeriesError::Boundary)?;
                    let raw_gone = self.goal_by_report_dates()
                        && self.raw_floor.is_some_and(|floor| p.period.from < floor);
                    if raw_gone || reads_raw_before(&side.reads, self.raw_floor) {
                        PreviousSide::Refused(comparison_error(
                            "raw_not_retained",
                            "Подробные данные прошлого периода уже удалены сроком хранения.",
                        ))
                    } else {
                        raw_rows =
                            raw_rows.saturating_add(estimated_all_days_raw_rows(&plan, facts));
                        PreviousSide::Read(p, side)
                    }
                }
            },
        };
        if self.raw_path() {
            check_raw_budget(req.period, raw_rows).map_err(SeriesError::Reject)?;
        }
        let grid = series_grid(req.period, self.interval, self.bounds(), req.now)
            .ok_or(SeriesError::Boundary)?;
        let shift = match &previous {
            PreviousSide::Read(p, _) => Some(PairedShift {
                period_days: req.period.day_count(),
                until: p.until,
            }),
            _ => None,
        };
        let windows =
            point_windows(&grid, self.bounds(), req.now, shift).ok_or(SeriesError::Boundary)?;
        let period_days: BTreeSet<NaiveDate> = period_dates(req.period).into_iter().collect();
        let hourly_project = self.interval == SeriesInterval::Hour && req.matches_project_timezone;
        let previous_reads = match &previous {
            PreviousSide::Read(_, side) => side.reads.as_slice(),
            _ => &[],
        };
        let pre_floor = current
            .reads
            .iter()
            .chain(previous_reads)
            .map(|(date, _)| *date)
            .filter(|date| hourly_project && self.project_days.is_pre_floor(*date))
            .collect();
        Ok(SeriesPlan {
            current,
            previous,
            legacy_days: current_plan
                .legacy_metrics_v_days
                .into_iter()
                .filter(|day| period_days.contains(day))
                .collect(),
            windows,
            window_days: self.window_days(),
            pre_floor,
        })
    }

    /// `freshness` on the series' day boundaries ([`DayBounds::freshness`]).
    fn freshness(&self, processed_until: DateTime<Utc>) -> Freshness {
        self.bounds()
            .freshness(processed_until, self.req.period, self.req.now)
    }

    /// Points, the comparison echo or its `errors[]` block, freshness,
    /// legacy days and the gaps of both actual intervals.
    pub fn build(
        &self,
        plan: &SeriesPlan,
        gaps: &[(DateTime<Utc>, DateTime<Utc>, GapReason)],
        current: &SideReadings,
        previous: Option<&SideReadings>,
        goals: &SeriesGoals,
        processed_until: DateTime<Utc>,
    ) -> BuiltSeries {
        let req = self.req;
        let (comparison, paired) = match (&plan.previous, previous) {
            (PreviousSide::Read(..), Some(readings)) => {
                (SeriesComparison::Previous, Some(readings))
            }
            (PreviousSide::IncompleteBaseline(_), _) => {
                (SeriesComparison::IncompleteBaseline, None)
            }
            _ => (SeriesComparison::None, None),
        };
        let values = point_values(&plan.windows, gaps, current, paired);
        let values = match self.goal {
            Some(goal) => with_goals(
                values,
                &plan.windows,
                goal.trusted_server,
                &goals.current,
                paired.and(goals.previous.as_ref()),
            ),
            None => values,
        };
        let (echo, compare_error) = match &plan.previous {
            PreviousSide::Read(p, _) | PreviousSide::IncompleteBaseline(p) => {
                (Some(comparison_echo(p)), None)
            }
            PreviousSide::Refused(error) => (None, Some(error.clone())),
            PreviousSide::None => (None, None),
        };
        BuiltSeries {
            timeseries: assemble_timeseries(
                self.metric,
                self.interval,
                &values,
                comparison,
                req.matches_project_timezone,
            ),
            comparison: echo,
            compare_error,
            freshness: self.freshness(processed_until),
            legacy_days: plan.legacy_days.clone(),
            data_gaps: select_for_report(
                gaps,
                plan.current.span,
                plan.previous_side().map(|side| side.span),
            ),
        }
    }
}
