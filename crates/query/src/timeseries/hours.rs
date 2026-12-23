//! Hourly points in the project timezone: which point of its analytic day
//! a bucket, an event or a window count belongs to.
//!
//! A point takes the data of its own analytic day whose moment lies in the
//! point. Before `timezone_floor_date` the points are estimates (metrics.md
//! «Временные ряды»): data of day D goes to D's points by the stored
//! `analytic_date`, and a moment outside D's estimated span is clamped into
//! D's first or last point, so the hours of D sum to D's KPI and no other
//! day takes them (coordinator decision 2026-12-09).

use super::reads::DayFold;
use crate::gaps::Interval;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::DayTotals;
use std::collections::BTreeMap;

/// Point windows of one side by analytic date, in grid order.
pub type DayWindows = BTreeMap<NaiveDate, Vec<Interval>>;

/// Hourly totals keyed by a point's actual interval.
pub type HourTotals = BTreeMap<(DateTime<Utc>, DateTime<Utc>), DayTotals>;

/// A window a raw day folds: its key (the point's actual interval) and
/// the moments it takes (`reach`), wider than the key for the first and
/// last point of a day before the timezone floor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayWindow {
    pub key: Interval,
    pub reach: Interval,
}

impl DayWindow {
    fn takes(&self, moment: DateTime<Utc>) -> bool {
        self.reach.start <= moment && moment < self.reach.end
    }
}

/// The windows of one day with their reach. A day before the floor
/// stretches its first and last non-empty windows to every moment; a day
/// whose estimated span is empty puts everything into its one point.
pub fn reaching(windows: &[Interval], pre_floor: bool) -> Vec<DayWindow> {
    let mut out: Vec<DayWindow> = windows
        .iter()
        .map(|key| DayWindow {
            key: *key,
            reach: *key,
        })
        .collect();
    if !pre_floor || out.is_empty() {
        return out;
    }
    let non_empty: Vec<usize> = (0..out.len())
        .filter(|i| out[*i].key.start < out[*i].key.end)
        .collect();
    let (first, last) = match (non_empty.first(), non_empty.last()) {
        (Some(first), Some(last)) => (*first, *last),
        _ => (0, 0),
    };
    out[first].reach.start = DateTime::<Utc>::MIN_UTC;
    out[last].reach.end = DateTime::<Utc>::MAX_UTC;
    out
}

/// Totals of every point of a side from its day folds: buckets by their
/// `analytic_date` into that day's point, window visitors by key.
pub fn hour_totals(
    windows: &DayWindows,
    is_pre_floor: impl Fn(NaiveDate) -> bool,
    folds: BTreeMap<NaiveDate, DayFold>,
) -> HourTotals {
    let reaches: BTreeMap<NaiveDate, Vec<DayWindow>> = windows
        .iter()
        .map(|(date, day)| (*date, reaching(day, is_pre_floor(*date))))
        .collect();
    let mut totals = HourTotals::new();
    for fold in folds.into_values() {
        for bucket in fold.buckets {
            let window = reaches
                .get(&bucket.analytic_date)
                .and_then(|day| day.iter().find(|w| w.takes(bucket.bucket_utc)));
            if let Some(window) = window {
                let entry = totals
                    .entry((window.key.start, window.key.end))
                    .or_default();
                *entry = entry.saturating_add(bucket.totals);
            }
        }
        for (key, visitors) in fold.window_visitors {
            let entry = totals.entry(key).or_default();
            entry.visitors = entry.visitors.saturating_add(visitors);
        }
    }
    totals
}
