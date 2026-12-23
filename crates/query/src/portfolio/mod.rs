//! `getPortfolioReport` (3-10 S7; metrics.md «Портфель», консилиум Q6).
//!
//! Every active project is a report of its own: its timezone, its «today»,
//! its `until`, gaps and first analytic day. This module plans what each
//! project reads ([`plan_project`]), folds the days it was given
//! ([`numbers`]) and assembles the answer ([`assemble`]). The HTTP handler
//! and the golden harness call the same functions; only the day folds come
//! from different places (ClickHouse there, fixture inputs through F here).

mod assemble;
mod collection;
mod numbers;
#[cfg(test)]
mod raw_tests;
#[cfg(test)]
mod tests;

pub use assemble::{PortfolioEnvelope, PortfolioRow, assemble_portfolio};
pub use collection::{NO_RECENT_LIMIT, collection_status};
pub use numbers::{
    DayFold, GoalValueCounts, ProjectNumbers, SideNumbers, day_fold_of_counts, day_fold_of_events,
    project_numbers,
};

use crate::compare::{CompareMode, PreviousPeriod};
use crate::comparison::{actual_interval, comparison_interval};
use crate::error::ReportReject;
use crate::gaps::{DataGap, GapReason, Interval, interval_unavailable, select_for_report};
use crate::overview::comparison_side;
use crate::period::{Period, check_agg_floor, local_today};
use crate::request::{ReportQuery, validate_report_query};
use crate::routing::{DayFacts, DaySource, matching_day_cut, matching_day_source, plan_period};
use crate::slo::{ReportClass, report_class};
use crate::timeseries::ProjectDays;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use std::collections::BTreeMap;

/// The zone of the period checks when the organization has no active
/// project (Q6).
const NO_PROJECT_ZONE: &str = "Etc/UTC";

/// The validated query shared by every project of the portfolio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortfolioRequest {
    pub period: Period,
    pub compare: CompareMode,
    pub now: DateTime<Utc>,
}

/// One merged gap of a project's environment: `[from, to)` and why.
pub type MergedGap = (DateTime<Utc>, DateTime<Utc>, GapReason);

/// The query string checks of a single report, with one difference (Q6):
/// `period_in_future` only when `from` is later than the «today» of every
/// project, that is of the easternmost one; no project — UTC.
pub fn validate_portfolio_query(
    from: &str,
    to: &str,
    compare: Option<&str>,
    zones: &[Tz],
    now: DateTime<Utc>,
) -> Result<PortfolioRequest, ReportReject> {
    let eastern = zones
        .iter()
        .max_by_key(|zone| local_today(now, **zone))
        .map_or(NO_PROJECT_ZONE, |zone| zone.name());
    let req = validate_report_query(ReportQuery {
        from,
        to,
        timezone: None,
        compare,
        project_timezone: eastern,
        now,
    })?;
    Ok(PortfolioRequest {
        period: req.period,
        compare: req.compare,
        now,
    })
}

/// `history_not_retained` by the latest non-NULL `agg_floor_date` of the
/// active projects (metrics.md «Портфель», Q6).
pub fn check_portfolio_history(
    period: Period,
    agg_floors: impl IntoIterator<Item = Option<NaiveDate>>,
) -> Result<(), ReportReject> {
    check_agg_floor(period, agg_floors.into_iter().flatten().max())
}

/// What the plan needs of one project from the control plane.
#[derive(Debug, Clone, Copy)]
pub struct ProjectFrame {
    pub zone: Tz,
    pub first_analytic_date: Option<NaiveDate>,
    pub agg_floor: Option<NaiveDate>,
    pub raw_floor: Option<NaiveDate>,
}

/// One analytic day a side reads: from aggregates, or F over raw rows
/// accepted before `cut` (none: the whole day).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayRead {
    pub date: NaiveDate,
    pub source: DaySource,
    pub cut: Option<DateTime<Utc>>,
}

/// The days of one side, or none when its interval lies wholly in gaps.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SidePlan {
    pub unavailable: bool,
    pub days: Vec<DayRead>,
}

/// What the comparison of one project reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Baseline {
    /// `compare=none`.
    Absent,
    /// The previous period starts before the project's first analytic day.
    Incomplete,
    /// The previous period is older than the project's aggregates, or a
    /// day of it would read raw past `raw_floor_date`. The portfolio has
    /// no `errors[]`, so the side counts as unavailable (decision S7-3).
    NotRetained,
    Read(SidePlan),
}

/// The plan of one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectPlan {
    pub previous: Option<PreviousPeriod>,
    pub current: SidePlan,
    pub baseline: Baseline,
    pub gaps: Vec<DataGap>,
    pub legacy_metrics_v_days: Vec<NaiveDate>,
}

impl ProjectPlan {
    /// The paired «today» cut (`comparison_until`) of a full baseline.
    pub fn comparison_until(&self) -> Option<DateTime<Utc>> {
        self.previous
            .as_ref()
            .filter(|p| !p.incomplete_baseline)
            .and_then(|p| p.until)
    }

    /// Every day either side reads, for the loaders.
    pub fn reads(&self) -> impl Iterator<Item = &DayRead> {
        let previous = match &self.baseline {
            Baseline::Read(side) => side.days.as_slice(),
            _ => &[],
        };
        self.current.days.iter().chain(previous)
    }
}

/// The first and last date either side of any project can read: the
/// period, and before it the previous period only when there is one.
pub fn read_window(request: &PortfolioRequest) -> (NaiveDate, NaiveDate) {
    let period = request.period;
    if request.compare == CompareMode::None {
        return (period.from, period.to);
    }
    let from = period
        .from
        .checked_sub_signed(chrono::Duration::days(period.day_count()))
        .unwrap_or(period.from);
    (from, period.to)
}

/// What bounds the raw days of one project besides routing: its first
/// analytic day, its day boundaries and its merged gaps.
#[derive(Clone, Copy)]
struct RawBounds<'a> {
    first_analytic_date: Option<NaiveDate>,
    days: ProjectDays<'a>,
    merged: &'a [MergedGap],
    now: DateTime<Utc>,
}

impl RawBounds<'_> {
    /// A raw day that cannot hold a row the report counts (review M1 a,
    /// decision S7-10): before the first analytic day there is no event
    /// (metrics.md «Портфель»), and a day whose instants up to its cut lie
    /// wholly in gaps has nothing the report may show. Such a day is
    /// `Empty`, never a raw read. The instants are the day's widest window
    /// (an estimate before the zone floor), so a day is emptied only when
    /// even that is covered.
    fn holds_nothing(&self, date: NaiveDate, cut: Option<DateTime<Utc>>) -> bool {
        if self.first_analytic_date.is_some_and(|first| date < first) {
            return true;
        }
        let Some((start, end)) = self.days.day_window(date) else {
            return false;
        };
        let end = end.min(cut.unwrap_or(end)).min(self.now);
        start < end && interval_unavailable(Interval { start, end }, self.merged)
    }
}

/// A side's days up to the project's «today» (and, for a paired baseline,
/// up to its `until`: later days pair with current days not yet come),
/// each with its cut. A partial
/// aggregate day (the paired «today» before `until`) reads raw: `agg_15m`
/// has no visitors (decision S7-2, as the series of S1).
fn side_days(
    period: Period,
    until: Option<DateTime<Utc>>,
    frame: &ProjectFrame,
    facts: &BTreeMap<NaiveDate, DayFacts>,
    bounds: RawBounds<'_>,
) -> Vec<DayRead> {
    let now = bounds.now;
    let today = local_today(now, frame.zone);
    let last = until.map_or(today, |until| {
        today.min(until.with_timezone(&frame.zone).date_naive())
    });
    plan_period(period, frame.raw_floor, facts)
        .days
        .into_iter()
        .filter(|day| day.date <= last)
        .map(|day| {
            let cut = matching_day_cut(day.date, until, frame.zone, now);
            let source = match matching_day_source(day.source, cut.partial, false, true) {
                DaySource::Raw if bounds.holds_nothing(day.date, cut.cut) => DaySource::Empty,
                source => source,
            };
            DayRead {
                date: day.date,
                source,
                cut: cut.cut,
            }
        })
        .collect()
}

fn reads_raw_past_floor(days: &[DayRead], raw_floor: Option<NaiveDate>) -> bool {
    days.iter()
        .any(|day| day.source == DaySource::Raw && raw_floor.is_some_and(|floor| day.date < floor))
}

/// The comparison side of one project.
fn baseline(
    previous: Option<&PreviousPeriod>,
    frame: &ProjectFrame,
    facts: &BTreeMap<NaiveDate, DayFacts>,
    unavailable: bool,
    bounds: RawBounds<'_>,
) -> Baseline {
    let Some(previous) = previous else {
        return Baseline::Absent;
    };
    if previous.incomplete_baseline {
        return Baseline::Incomplete;
    }
    if frame
        .agg_floor
        .is_some_and(|floor| previous.period.from < floor)
    {
        return Baseline::NotRetained;
    }
    let days = side_days(previous.period, previous.until, frame, facts, bounds);
    if reads_raw_past_floor(&days, frame.raw_floor) {
        return Baseline::NotRetained;
    }
    Baseline::Read(SidePlan {
        unavailable,
        days: if unavailable { Vec::new() } else { days },
    })
}

/// What one project reads, with its gaps (metrics.md «Портфель»). A
/// project whose «today» is earlier than `from` has an empty actual
/// interval: nothing is read, counters are 0 (Q6). `days` are the
/// project's analytic day boundaries (its timezone history).
pub fn plan_project(
    request: &PortfolioRequest,
    frame: &ProjectFrame,
    days: ProjectDays<'_>,
    facts: &BTreeMap<NaiveDate, DayFacts>,
    merged: &[MergedGap],
) -> ProjectPlan {
    let (period, now) = (request.period, request.now);
    let bounds = RawBounds {
        first_analytic_date: frame.first_analytic_date,
        days,
        merged,
        now,
    };
    let future = local_today(now, frame.zone) < period.from;
    let previous = comparison_side(
        period,
        frame.zone,
        now,
        frame.first_analytic_date,
        request.compare,
    );
    let interval = actual_interval(period, frame.zone, None, now)
        .map(|i| Interval {
            start: i.start,
            end: i.end.max(i.start),
        })
        .unwrap_or(Interval {
            start: now,
            end: now,
        });
    let previous_interval = comparison_interval(previous.as_ref(), frame.zone, now);
    let unavailable = !future && interval_unavailable(interval, merged);
    let current_days = if future || unavailable {
        Vec::new()
    } else {
        side_days(period, None, frame, facts, bounds)
    };
    let legacy_metrics_v_days = plan_period(period, frame.raw_floor, facts).legacy_metrics_v_days;
    let previous_unavailable = previous_interval.is_some_and(|i| interval_unavailable(i, merged));
    ProjectPlan {
        baseline: baseline(
            previous.as_ref(),
            frame,
            facts,
            previous_unavailable,
            bounds,
        ),
        current: SidePlan {
            unavailable,
            days: current_days,
        },
        gaps: select_for_report(merged, interval, previous_interval),
        legacy_metrics_v_days,
        previous,
    }
}

/// The paired «today» cut of a project's full baseline, if any: it needs
/// only the period, the zone and the first analytic day.
fn paired_until(request: &PortfolioRequest, frame: &ProjectFrame) -> Option<DateTime<Utc>> {
    comparison_side(
        request.period,
        frame.zone,
        request.now,
        frame.first_analytic_date,
        request.compare,
    )
    .filter(|p| !p.incomplete_baseline)
    .and_then(|p| p.until)
}

/// One permit, one class for the whole portfolio (Q6): the highest of the
/// projects' routes. A portfolio reads aggregates; a paired «today» cut
/// reads that day raw, which makes the class `raw`. Known before any
/// ClickHouse read.
pub fn portfolio_class(request: &PortfolioRequest, frames: &[ProjectFrame]) -> ReportClass {
    report_class(
        request.period,
        frames
            .iter()
            .any(|frame| paired_until(request, frame).is_some()),
    )
}
