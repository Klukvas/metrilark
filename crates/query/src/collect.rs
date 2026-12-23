//! 15-minute buckets of a side in a foreign report timezone.
//!
//! In a timezone other than the project's, events count on the report's
//! local date of their `accepted_at`, and a visit on the local date of its
//! first event (metrics.md «Периоды и timezone», «Визит»). F puts each
//! event's counters in the bucket of its own `accepted_at` and a visit with
//! its metrics in the bucket of its first event (`agg_15m`, ADR-0006 §6),
//! and every zone's offset is a multiple of 15 minutes, so the buckets of a
//! side's actual interval are exactly its events and visits. The buckets of
//! a partial day come from raw cut at `now` or `until` (`side_reads`), never
//! from a stored bucket the cut falls inside.

use crate::gaps::Interval;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::DayTotals;

/// One `agg_15m` bucket (storage → query).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Agg15mBucket {
    /// Analytic (project-TZ) date — filter matching-TZ folds by this, not UTC calendar.
    pub analytic_date: NaiveDate,
    pub bucket_utc: DateTime<Utc>,
    pub totals: DayTotals,
}

/// Totals of the buckets that start inside `span` (a side's actual
/// interval in the report's timezone). `visitors` stays 0: a report day of
/// a foreign timezone crosses two salts, and the assembly nulls it.
pub fn fold_buckets(buckets: &[Agg15mBucket], span: Interval) -> DayTotals {
    let mut acc = buckets
        .iter()
        .filter(|b| span.start <= b.bucket_utc && b.bucket_utc < span.end)
        .fold(DayTotals::default(), |sum, b| sum.saturating_add(b.totals));
    acc.visitors = 0;
    acc
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn bucket(day: u32, hour: u32, minute: u32, pageviews: u64, visits: u64) -> Agg15mBucket {
        Agg15mBucket {
            analytic_date: NaiveDate::from_ymd_opt(2026, 11, day).unwrap(),
            bucket_utc: Utc
                .with_ymd_and_hms(2026, 11, day, hour, minute, 0)
                .unwrap(),
            totals: DayTotals {
                visitors: 1,
                visits,
                pageviews,
                ..DayTotals::default()
            },
        }
    }

    /// Golden 27: a visit of one Kyiv visitor-day accepted 10.11 23:55Z
    /// and 11.11 00:05Z. F puts the visit and the first pageview in the
    /// 23:45Z bucket, the second pageview in 00:00Z, so a UTC report dates
    /// the visit 10.11 and counts one pageview on each day.
    #[test]
    fn visit_crossing_foreign_midnight_counts_on_its_first_event() {
        let buckets = [bucket(10, 23, 45, 1, 1), bucket(11, 0, 0, 1, 0)];
        let day = |d: u32| Interval {
            start: Utc.with_ymd_and_hms(2026, 11, d, 0, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 11, d + 1, 0, 0, 0).unwrap(),
        };
        let first = fold_buckets(&buckets, day(10));
        assert_eq!((first.pageviews, first.visits, first.visitors), (1, 1, 0));
        let second = fold_buckets(&buckets, day(11));
        assert_eq!((second.pageviews, second.visits), (1, 0));
    }

    #[test]
    fn span_is_half_open() {
        let buckets = [bucket(10, 22, 0, 2, 1), bucket(10, 22, 15, 3, 1)];
        let span = Interval {
            start: Utc.with_ymd_and_hms(2026, 11, 10, 22, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 11, 10, 22, 15, 0).unwrap(),
        };
        assert_eq!(fold_buckets(&buckets, span).pageviews, 2);
    }
}
