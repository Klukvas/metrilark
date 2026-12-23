//! Values of the points of a series and `data.timeseries` (metrics.md
//! «Временные ряды», «Сравнение периодов», «Разрывы данных»).
//!
//! A point is a small overview: its totals go through the same value rules
//! as `ReportMetric` (`overview::metric_json`), and only the point fields
//! are kept.

use super::goal::{GoalReadings, PointGoal, goal_point_metric};
use super::grid::{DayBounds, GridPoint, PairedPoint, SeriesInterval};
use super::hours::HourTotals;
use crate::collect::Agg15mBucket;
use crate::compare::CompareMode;
use crate::error::ReportReject;
use crate::gaps::{GapReason, Interval, interval_unavailable};
use crate::goals::{GoalSide, VisitorsSide};
use crate::overview::{SideTotals, metric_estimate, metric_json, metric_unit};
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::DayTotals;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// `MetricKey` (OpenAPI) of a series.
pub const METRIC_KEYS: [&str; 10] = [
    "visitors",
    "visits",
    "pageviews",
    "events",
    "server_events",
    "views_per_visit",
    "bounce_rate",
    "visit_duration",
    "conversion_rate",
    "goal_events",
];

/// `metric` is required and one of [`METRIC_KEYS`].
pub fn parse_metric(raw: Option<&str>) -> Result<&'static str, ReportReject> {
    let raw = raw.ok_or(ReportReject::field("query.metric", "required"))?;
    METRIC_KEYS
        .into_iter()
        .find(|key| *key == raw)
        .ok_or(ReportReject::field("query.metric", "invalid_format"))
}

/// Metrics of a goal: they need `goal_id`.
pub fn is_goal_metric(metric: &str) -> bool {
    matches!(metric, "conversion_rate" | "goal_events")
}

/// What one side of a series has read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SideReadings {
    /// Report in the project timezone: totals per analytic day, visitors as
    /// visitor-days. A day cut by `now` or `until` holds the cut totals.
    Days(BTreeMap<NaiveDate, DayTotals>),
    /// Foreign report timezone: 15-minute buckets (on the grid of every
    /// local midnight, ADR-0006 §7), already cut by the side's end. No
    /// visitors: they are null there.
    Buckets(Vec<Agg15mBucket>),
    /// Hourly points in the project timezone, keyed by the point's actual
    /// interval: counters and visits from the 15-minute buckets of the
    /// point's own analytic day, visitors unique within the window
    /// (`hourly_unique`) — see `hours`.
    Hours(HourTotals),
}

/// Buckets of `span`; `buckets` are sorted by `bucket_utc`.
fn bucket_totals(buckets: &[Agg15mBucket], span: Interval) -> DayTotals {
    let from = buckets.partition_point(|b| b.bucket_utc < span.start);
    let to = buckets.partition_point(|b| b.bucket_utc < span.end);
    buckets[from..to.max(from)]
        .iter()
        .fold(DayTotals::default(), |sum, b| sum.saturating_add(b.totals))
}

impl SideReadings {
    fn totals(&self, dates: (NaiveDate, NaiveDate), span: Interval) -> DayTotals {
        let (first_day, next_day) = dates;
        match self {
            Self::Days(days) if first_day < next_day => days
                .range(first_day..next_day)
                .fold(DayTotals::default(), |sum, (_, day)| {
                    sum.saturating_add(*day)
                }),
            Self::Days(_) => DayTotals::default(),
            Self::Buckets(buckets) => bucket_totals(buckets, span),
            Self::Hours(totals) => totals
                .get(&(span.start, span.end))
                .copied()
                .unwrap_or_default(),
        }
    }
}

/// The actual intervals of one point and of its paired point: the point
/// up to `now`, the paired one up to `until` (and `now`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointWindow {
    pub point: GridPoint,
    pub current: Interval,
    pub paired: Option<(PairedPoint, Interval)>,
}

/// The previous side's shift: period length `n` and the cut of the
/// paired «today» (`accepted_at < until`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairedShift {
    pub period_days: i64,
    pub until: Option<DateTime<Utc>>,
}

/// Windows of every point. `None` when a paired boundary does not exist.
pub fn point_windows(
    points: &[GridPoint],
    bounds: DayBounds<'_>,
    now: DateTime<Utc>,
    shift: Option<PairedShift>,
) -> Option<Vec<PointWindow>> {
    points
        .iter()
        .map(|point| {
            let current = Interval {
                start: point.start,
                end: point.end.min(now),
            };
            let paired = match shift {
                None => None,
                Some(shift) => {
                    let paired = point.paired(shift.period_days, bounds)?;
                    let cut = shift.until.map_or(now, |until| until.min(now));
                    let span = Interval {
                        start: paired.start,
                        end: paired.end.min(cut).max(paired.start),
                    };
                    Some((paired, span))
                }
            };
            Some(PointWindow {
                point: *point,
                current,
                paired,
            })
        })
        .collect()
}

/// Totals of one point and of its paired point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointValues {
    pub point: GridPoint,
    pub current: SideTotals,
    pub previous: Option<SideTotals>,
    /// The goal's counts of a goal series.
    pub goal: Option<PointGoal>,
}

/// Totals of every point. A point whose actual interval lies entirely in
/// declared gaps is unavailable.
pub fn point_values(
    windows: &[PointWindow],
    gaps: &[(DateTime<Utc>, DateTime<Utc>, GapReason)],
    current: &SideReadings,
    previous: Option<&SideReadings>,
) -> Vec<PointValues> {
    windows
        .iter()
        .map(|window| {
            let point = window.point;
            let current = SideTotals {
                totals: current.totals((point.first_day, point.next_day), window.current),
                unavailable: interval_unavailable(window.current, gaps),
            };
            let previous = previous
                .zip(window.paired)
                .map(|(readings, (paired, span))| SideTotals {
                    totals: readings.totals((paired.first_day, paired.next_day), span),
                    unavailable: interval_unavailable(span, gaps),
                });
            PointValues {
                point,
                current,
                previous,
                goal: None,
            }
        })
        .collect()
}

/// Points of a goal series: each point's goal counts beside its visitors
/// denominator (the same day reads), unavailable where the point is.
pub fn with_goals(
    values: Vec<PointValues>,
    windows: &[PointWindow],
    trusted_server: bool,
    current: &GoalReadings,
    previous: Option<&GoalReadings>,
) -> Vec<PointValues> {
    values
        .into_iter()
        .zip(windows)
        .map(|(value, window)| {
            let point = window.point;
            let current_goal = GoalSide {
                unavailable: value.current.unavailable,
                ..current.side((point.first_day, point.next_day), window.current)
            };
            let previous_goal = previous.zip(window.paired).zip(value.previous).map(
                |((readings, (paired, span)), totals)| {
                    let side = GoalSide {
                        unavailable: totals.unavailable,
                        ..readings.side((paired.first_day, paired.next_day), span)
                    };
                    (side, visitors_side(totals))
                },
            );
            PointValues {
                goal: Some(PointGoal {
                    trusted_server,
                    current: current_goal,
                    visitors: visitors_side(value.current),
                    previous: previous_goal,
                }),
                ..value
            }
        })
        .collect()
}

fn visitors_side(totals: SideTotals) -> VisitorsSide {
    VisitorsSide {
        visitors: totals.totals.visitors,
        unavailable: totals.unavailable,
    }
}

/// How the comparison reaches the points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesComparison {
    /// `compare=none`, or the comparison block went to `errors[]`.
    None,
    /// Previous period earlier than the first analytic day: every point
    /// carries `previous: null`, `previous_reason: incomplete_baseline`.
    IncompleteBaseline,
    /// Paired points are read.
    Previous,
}

const POINT_FIELDS: [&str; 9] = [
    "value",
    "reason",
    "numerator",
    "denominator",
    "low_sample",
    "previous",
    "previous_reason",
    "previous_numerator",
    "previous_denominator",
];

fn instant(moment: DateTime<Utc>) -> String {
    crate::clock::report_instant(moment)
}

fn point_json(
    metric: &str,
    values: &PointValues,
    comparison: SeriesComparison,
    matches_project_timezone: bool,
) -> Value {
    let compare = match comparison {
        SeriesComparison::None => CompareMode::None,
        _ => CompareMode::PreviousPeriod,
    };
    let incomplete_baseline = comparison == SeriesComparison::IncompleteBaseline;
    let full = match values.goal {
        Some(goal) => goal_point_metric(
            metric,
            goal,
            compare,
            incomplete_baseline,
            matches_project_timezone,
        ),
        None => metric_json(
            metric,
            values.current,
            values.previous,
            compare,
            incomplete_baseline,
            matches_project_timezone,
        ),
    };
    let mut point = Map::new();
    point.insert("start".into(), json!(instant(values.point.start)));
    point.insert("end".into(), json!(instant(values.point.end)));
    for field in POINT_FIELDS {
        if let Some(value) = full.get(field) {
            point.insert(field.into(), value.clone());
        }
    }
    if comparison == SeriesComparison::IncompleteBaseline {
        point.insert("previous".into(), Value::Null);
        point.insert("previous_reason".into(), json!("incomplete_baseline"));
    }
    point.insert("incomplete".into(), json!(values.point.incomplete));
    Value::Object(point)
}

/// `data.timeseries` of a series.
pub fn assemble_timeseries(
    metric: &str,
    interval: SeriesInterval,
    values: &[PointValues],
    comparison: SeriesComparison,
    matches_project_timezone: bool,
) -> Value {
    let points: Vec<Value> = values
        .iter()
        .map(|v| point_json(metric, v, comparison, matches_project_timezone))
        .collect();
    let hourly = interval == SeriesInterval::Hour;
    let unit = if hourly && metric == "visitors" {
        "visitors"
    } else {
        metric_unit(metric)
    };
    let mut result = json!({
        "metric": metric,
        "interval": interval.as_str(),
        "unit": unit,
        "estimate": metric_estimate(metric),
        "points": points,
    });
    // Visitors of an hour are unique within it and do not add up to the
    // day's visitor-days; an hourly conversion shares that basis
    // (metrics.md «Временные ряды»).
    match (metric, hourly) {
        ("visitors", false) => result["basis"] = json!("daily_unique_sum"),
        ("visitors" | "conversion_rate", true) => result["basis"] = json!("hourly_unique"),
        _ => {}
    }
    result
}
