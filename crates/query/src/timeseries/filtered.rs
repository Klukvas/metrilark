//! A series' raw day under a report filter (3-10 S9): the same fold as
//! [`super::fold_raw_day`] over the population the filter accepts
//! (metrics.md «Фильтры»).

use super::hours::DayWindow;
use super::reads::DayFold;
use crate::collect::Agg15mBucket;
use crate::goals::GoalDimKey;
use crate::population::population_series_day;
use metrilark_metrics::{PopulationFilter, RawEvent};

/// `events` — the day cut by the side's end. A window with no event of the
/// day is left out, as F leaves it out of [`super::fold_raw_day`].
pub fn fold_filtered_raw_day(
    events: &[RawEvent],
    windows: &[DayWindow],
    goal: Option<&GoalDimKey>,
    filter: &dyn PopulationFilter,
) -> DayFold {
    let Some(analytic_date) = events.first().map(|e| e.analytic_date) else {
        return DayFold::default();
    };
    let reached: Vec<&DayWindow> = windows
        .iter()
        .filter(|window| {
            events
                .iter()
                .any(|e| window.reach.start <= e.accepted_at && e.accepted_at < window.reach.end)
        })
        .collect();
    let spans: Vec<_> = reached
        .iter()
        .map(|window| (window.reach.start, window.reach.end))
        .collect();
    let day = population_series_day(events, None, filter, &spans, goal);
    let keyed = || {
        reached
            .iter()
            .zip(&day.windows)
            .map(|(window, read)| ((window.key.start, window.key.end), *read))
    };
    DayFold {
        totals: day.totals,
        buckets: day
            .buckets
            .iter()
            .map(|(bucket_utc, totals)| Agg15mBucket {
                analytic_date,
                bucket_utc: *bucket_utc,
                totals: *totals,
            })
            .collect(),
        goal: day.goal,
        window_visitors: keyed()
            .map(|(key, (totals, _))| (key, totals.visitors))
            .collect(),
        window_goals: if goal.is_some() {
            keyed().map(|(key, (_, side))| (key, side)).collect()
        } else {
            Default::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::golden_harness::raw;
    use crate::timeseries::fold_raw_day;
    use crate::{Interval, ReportFilter};
    use chrono::{DateTime, TimeZone, Utc};
    use metrilark_metrics::Unfiltered;

    fn at(hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 11, hour, minute, 0).unwrap()
    }

    fn hour(start: u32) -> DayWindow {
        let span = Interval {
            start: at(start, 0),
            end: at(start + 1, 0),
        };
        DayWindow {
            key: span,
            reach: span,
        }
    }

    fn events() -> Vec<RawEvent> {
        vec![
            raw(Some(1), "pageview", at(10, 0), at(10, 0), "/a", "e1"),
            raw(Some(1), "signup", at(10, 20), at(10, 20), "/a", "e2"),
            raw(Some(2), "pageview", at(12, 0), at(12, 0), "/b", "e3"),
        ]
    }

    #[test]
    fn without_a_filter_it_is_the_raw_day_fold() {
        let windows = [hour(10), hour(11), hour(12)];
        assert_eq!(
            fold_filtered_raw_day(&events(), &windows, None, &Unfiltered),
            fold_raw_day(events(), &windows, None)
        );
    }

    #[test]
    fn hours_count_the_filtered_visits_and_visitors() {
        let windows = [hour(10), hour(12)];
        let filter = ReportFilter::parse(&["name:is:signup".to_owned()]).expect("filter");
        let fold = fold_filtered_raw_day(&events(), &windows, None, &filter);
        // The signup's visit is taken whole; visitor 2 has no signup.
        assert_eq!(fold.totals.events, 1);
        assert_eq!(fold.totals.pageviews, 0);
        assert_eq!(fold.totals.visits, 1);
        assert_eq!(fold.totals.visit_pageviews, 1);
        assert_eq!(fold.buckets.len(), 2);
        assert_eq!(fold.window_visitors[&(at(10, 0), at(11, 0))], 1);
        assert_eq!(fold.window_visitors[&(at(12, 0), at(13, 0))], 0);
    }
}
