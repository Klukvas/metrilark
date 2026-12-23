//! Which analytic days a side of a series reads, and from where
//! (ADR-0006 §6–7 routing; metrics.md «Сравнение периодов»).
//!
//! A day that only partly lies before the side's end (`now` for the
//! current side, `until` for the previous one) is read from raw with that
//! cut: `agg_15m` has no visitors, so an aggregate day cannot give the
//! visitor-days of its first hours (the goals rule of 3-05,
//! `DaySourceRule::goals`). Days outside the side's actual interval are not
//! read at all.

use super::goal::{GoalReadings, built_goal};
use super::grid::ProjectDays;
use super::hours::DayWindow;
use super::points::SideReadings;
use crate::collect::Agg15mBucket;
use crate::gaps::Interval;
use crate::goals::{GoalDimKey, GoalSide};
use crate::routing::{DaySource, PeriodPlan, matching_day_source};
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::{DayBuild, DayTotals, RawEvent, SourceCursor, build_day};
use std::collections::BTreeMap;

/// How one analytic day of a side is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DayRead {
    /// Frozen day without an aggregate: no events (ADR-0006 §6).
    Empty,
    /// Ready aggregate (`agg_day` in the project timezone, `agg_15m` elsewhere).
    Aggregates,
    /// `events_raw FINAL` through F, `accepted_at < cut` when cut.
    Raw { cut: Option<DateTime<Utc>> },
}

/// Reads of the plan's days that intersect `span` (the side's actual
/// interval). Boundaries of analytic days come from the project history;
/// a day before the timezone floor is a complete past day, kept when its
/// widest window touches the span (the buckets are cut by instants later).
/// `by_buckets`: the side is summed from 15-minute buckets (a foreign
/// timezone, where visitors are null), so an aggregate day cut on a bucket
/// edge — a local midnight — keeps its buckets; only a cut inside a bucket
/// (`now`, `until`) needs raw. `None` when a boundary does not exist.
pub fn side_reads(
    plan: &PeriodPlan,
    project_days: ProjectDays<'_>,
    span: Interval,
    force_raw: bool,
    by_buckets: bool,
) -> Option<Vec<(NaiveDate, DayRead)>> {
    let mut reads = Vec::new();
    for day in &plan.days {
        let (start, end) = project_days.day_window(day.date)?;
        if end <= span.start || start >= span.end {
            continue;
        }
        let inside_bucket = !by_buckets || !on_bucket_edge(span.end);
        let partial = !project_days.is_pre_floor(day.date) && end > span.end && inside_bucket;
        let read = match matching_day_source(day.source, partial, force_raw, true) {
            DaySource::Empty => DayRead::Empty,
            DaySource::Aggregates { .. } => DayRead::Aggregates,
            DaySource::Raw => DayRead::Raw {
                cut: partial.then_some(span.end),
            },
        };
        reads.push((day.date, read));
    }
    Some(reads)
}

/// `agg_15m` buckets start every 15 minutes of UTC (every zone's offset is
/// a multiple of 15 minutes, so local midnights are bucket edges).
fn on_bucket_edge(moment: DateTime<Utc>) -> bool {
    moment.timestamp_subsec_nanos() == 0 && moment.timestamp().rem_euclid(BUCKET_SECONDS) == 0
}

const BUCKET_SECONDS: i64 = 15 * 60;

/// Whether any raw read of a side falls before `raw_floor`: its raw is gone
/// (metrics.md «Raw удалён сроком хранения»).
pub fn reads_raw_before(reads: &[(NaiveDate, DayRead)], raw_floor: Option<NaiveDate>) -> bool {
    raw_floor.is_some_and(|floor| {
        reads
            .iter()
            .any(|(date, read)| matches!(read, DayRead::Raw { .. }) && *date < floor)
    })
}

/// What a day gave: its totals, its 15-minute buckets, the goal's counts
/// and, for hourly points, the unique visitors and goal counts of each
/// asked window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DayFold {
    pub totals: DayTotals,
    pub buckets: Vec<Agg15mBucket>,
    pub goal: GoalSide,
    pub window_visitors: BTreeMap<(DateTime<Utc>, DateTime<Utc>), u64>,
    pub window_goals: BTreeMap<(DateTime<Utc>, DateTime<Utc>), GoalSide>,
}

/// How a side's day folds become readings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadingsShape {
    /// Totals per analytic day (project timezone, calendar points).
    Days,
    /// 15-minute buckets (foreign timezone).
    Buckets,
    /// Buckets plus window visitors (project timezone, hourly points).
    Hours,
}

/// Readings of a side by day (`Days`) or by 15-minute bucket (`Buckets`,
/// sorted, stopping at the side's end). Hourly readings are laid by
/// `hours::hour_totals`, which needs the side's points.
pub fn side_readings(
    by_day: bool,
    days: BTreeMap<NaiveDate, DayFold>,
    side_end: DateTime<Utc>,
) -> SideReadings {
    if by_day {
        return SideReadings::Days(
            days.into_iter()
                .map(|(date, fold)| (date, fold.totals))
                .collect(),
        );
    }
    let mut buckets: Vec<Agg15mBucket> = days
        .into_values()
        .flat_map(|fold| fold.buckets)
        .filter(|b| b.bucket_utc < side_end)
        .collect();
    buckets.sort_by_key(|b| b.bucket_utc);
    SideReadings::Buckets(buckets)
}

/// F of one raw day (events already cut by the side's end) as a series
/// reads it: the day totals, the buckets (visitors left out, as `agg_15m`
/// has none), the goal's counts and, for every window, F over the
/// window's events — its visitors and converted visitors are unique within
/// the window, by F's own rule.
pub fn fold_raw_day(
    mut events: Vec<RawEvent>,
    windows: &[DayWindow],
    goal: Option<&GoalDimKey>,
) -> DayFold {
    if events.is_empty() {
        return DayFold::default();
    }
    let build = build_day(&events, FOLD_SOURCE, FOLD_BUILT_AT);
    if !windows.is_empty() {
        events.sort_by_key(|e| e.accepted_at);
    }
    let mut window_visitors = BTreeMap::new();
    let mut window_goals = BTreeMap::new();
    for window in windows {
        let from = events.partition_point(|e| e.accepted_at < window.reach.start);
        let to = events.partition_point(|e| e.accepted_at < window.reach.end);
        if from >= to {
            continue;
        }
        let inside = build_day(&events[from..to], FOLD_SOURCE, FOLD_BUILT_AT);
        let key = (window.key.start, window.key.end);
        window_visitors.insert(key, inside.agg_day.map_or(0, |day| day.visitors));
        if let Some(goal) = goal {
            window_goals.insert(key, built_goal(&inside.agg_dim, goal));
        }
    }
    DayFold {
        goal: goal.map_or_else(GoalSide::default, |goal| built_goal(&build.agg_dim, goal)),
        window_visitors,
        window_goals,
        ..day_fold(&build)
    }
}

/// A report fold writes nothing: its cursor and build time are unused.
const FOLD_SOURCE: SourceCursor = SourceCursor {
    epoch: 0,
    txid: 0,
    seq: 0,
};
const FOLD_BUILT_AT: DateTime<Utc> = DateTime::<Utc>::UNIX_EPOCH;

/// F of one raw day as a series reads it: the day totals and the buckets,
/// visitors left out of the buckets as `agg_15m` has none.
pub fn day_fold(build: &DayBuild) -> DayFold {
    DayFold {
        totals: build
            .agg_day
            .as_ref()
            .map_or_else(DayTotals::default, DayTotals::from_agg_day),
        buckets: build
            .agg_15m
            .iter()
            .map(|row| Agg15mBucket {
                analytic_date: row.analytic_date,
                bucket_utc: row.bucket_utc,
                totals: DayTotals {
                    visitors: 0,
                    visits: row.visits,
                    pageviews: row.pageviews,
                    events: row.events,
                    server_events: row.server_events,
                    visit_pageviews: row.visit_pageviews,
                    bounces: row.bounces,
                    duration_us: row.duration_us,
                },
            })
            .collect(),
        ..DayFold::default()
    }
}

/// The goal's readings of a side's day folds: per analytic day, or per
/// window for hourly points.
pub fn goal_readings(hourly: bool, days: &BTreeMap<NaiveDate, DayFold>) -> GoalReadings {
    if hourly {
        return GoalReadings::windows_of(days.values().map(|fold| &fold.window_goals));
    }
    GoalReadings::Dates(days.iter().map(|(date, fold)| (*date, fold.goal)).collect())
}
