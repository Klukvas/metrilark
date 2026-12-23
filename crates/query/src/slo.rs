//! SLO `report_class` from day routing (ADR-0006 §7), not from the API route name.

use crate::compare::CompareMode;
use crate::filter::ReportFilter;
use crate::period::{Period, local_today};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;

/// Closed label set for report execution histograms (operations README).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportClass {
    /// Period ≤ 31 days served from aggregates (`agg_day` / `agg_dim_daily` / `agg_15m`).
    AggregatesShort,
    /// Period > 31 days from aggregates.
    AggregatesLong,
    /// Query form reads raw for **past** days (filters beyond aggregates, visit
    /// multi-filter, partial past day `until`, funnels). Today's incomplete day
    /// and dirty past days still on raw do **not** flip the class.
    Raw,
}

impl ReportClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AggregatesShort => "aggregates_short",
            Self::AggregatesLong => "aggregates_long",
            Self::Raw => "raw",
        }
    }
}

/// Classify a report from its period length and whether the **query form**
/// requires raw for past days. Dirty/today raw from collector lag is ignored
/// by the caller (pass `false` for a plain overview/breakdown).
pub fn report_class(period: Period, past_days_require_raw: bool) -> ReportClass {
    if past_days_require_raw {
        return ReportClass::Raw;
    }
    if period.day_count() > 31 {
        ReportClass::AggregatesLong
    } else {
        ReportClass::AggregatesShort
    }
}

/// Whether the request **form** will read `events_raw` for past days (ADR-0006 §7).
///
/// Today / dirty-collector raw must not flip the class — those are temporary
/// routing states, not form. Detects: a filter beyond aggregates, foreign-TZ
/// breakdown, and breakdown with comparison `until` on a past aggregate day.
pub fn form_requires_past_raw(
    filters: &[String],
    breakdown: bool,
    compare: CompareMode,
    period: Period,
    report_tz: Tz,
    now: DateTime<Utc>,
    matches_project_timezone: bool,
) -> bool {
    filters_require_raw(filters)
        || foreign_breakdown(breakdown, matches_project_timezone)
        || breakdown_until_on_past_day(breakdown, compare, period, report_tz, now)
}

/// A filter reads raw for past days unless `agg_dim_daily` answers it
/// exactly (3-10 S9-1, [`crate::filter::AggregateFilter`]). A day whose
/// top-K folded the dimension still sends such a filter to raw; that is
/// known only once the period's cells are read (ADR-0006 §7).
pub fn filters_require_raw(filters: &[String]) -> bool {
    !filters.is_empty()
        && ReportFilter::parse(filters)
            .ok()
            .and_then(|filter| filter.aggregate_form())
            .is_none()
}

/// ADR-0006 §7 table: «разбивки в чужой timezone» → events_raw FINAL.
pub fn foreign_breakdown(breakdown: bool, matches_project_timezone: bool) -> bool {
    breakdown && !matches_project_timezone
}

/// Breakdown + previous_period while today is in range → `until` cuts a past
/// aggregate day and `load_raw_day_dim` runs (overview uses agg_15m instead).
pub fn breakdown_until_on_past_day(
    breakdown: bool,
    compare: CompareMode,
    period: Period,
    report_tz: Tz,
    now: DateTime<Utc>,
) -> bool {
    if !breakdown || compare != CompareMode::PreviousPeriod {
        return false;
    }
    let today = local_today(now, report_tz);
    period.from <= today && today <= period.to
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, TimeZone};

    fn period(from: (i32, u32, u32), to: (i32, u32, u32)) -> Period {
        Period {
            from: NaiveDate::from_ymd_opt(from.0, from.1, from.2).unwrap(),
            to: NaiveDate::from_ymd_opt(to.0, to.1, to.2).unwrap(),
        }
    }

    #[test]
    fn short_and_long_aggregates_ignore_today_raw_flag() {
        let short = period((2026, 11, 1), (2026, 11, 10));
        assert_eq!(report_class(short, false), ReportClass::AggregatesShort);
        // Caller must not pass true merely because today/dirty is on raw.
        assert_eq!(report_class(short, false).as_str(), "aggregates_short");

        let long = period((2026, 1, 1), (2026, 3, 1));
        assert!(long.day_count() > 31);
        assert_eq!(report_class(long, false), ReportClass::AggregatesLong);
    }

    #[test]
    fn past_day_raw_form_is_raw_regardless_of_length() {
        let short = period((2026, 11, 1), (2026, 11, 10));
        assert_eq!(report_class(short, true), ReportClass::Raw);
        assert_eq!(report_class(short, true).as_str(), "raw");
    }

    #[test]
    fn thirty_one_days_stays_short() {
        let p = period((2026, 1, 1), (2026, 1, 31));
        assert_eq!(p.day_count(), 31);
        assert_eq!(report_class(p, false), ReportClass::AggregatesShort);
    }

    #[test]
    fn breakdown_until_on_past_day_is_raw() {
        let tz: Tz = "Etc/UTC".parse().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
        // Period includes today → previous_period sets until on a past day.
        let p = period((2026, 11, 5), (2026, 11, 11));
        assert!(form_requires_past_raw(
            &[],
            true,
            CompareMode::PreviousPeriod,
            p,
            tz,
            now,
            true,
        ));
        assert_eq!(
            report_class(p, true).as_str(),
            "raw",
            "breakdown+until must take heavy-raw SLO class"
        );
        // Overview with the same until form stays aggregates (agg_15m path).
        assert!(!form_requires_past_raw(
            &[],
            false,
            CompareMode::PreviousPeriod,
            p,
            tz,
            now,
            true,
        ));
        // Past-only period: no until → not raw from compare alone.
        let past = period((2026, 11, 1), (2026, 11, 10));
        assert!(!form_requires_past_raw(
            &[],
            true,
            CompareMode::PreviousPeriod,
            past,
            tz,
            now,
            true,
        ));
    }

    #[test]
    fn goals_without_filters_stay_aggregates_class() {
        // ADR-0006 §7: goals → aggregates_short/long; today/dirty raw does not flip.
        let short = period((2026, 11, 1), (2026, 11, 10));
        let tz: Tz = "Etc/UTC".parse().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
        assert!(!form_requires_past_raw(
            &[],
            false,
            CompareMode::PreviousPeriod,
            short,
            tz,
            now,
            true,
        ));
        assert_eq!(report_class(short, false).as_str(), "aggregates_short");
        let long = period((2026, 1, 1), (2026, 3, 1));
        assert_eq!(report_class(long, false).as_str(), "aggregates_long");
        assert_eq!(
            report_class(short, true).as_str(),
            "raw",
            "goal+filter form uses raw"
        );
    }

    #[test]
    fn multi_filter_and_prop_and_foreign_breakdown_are_raw() {
        let tz: Tz = "Europe/Kyiv".parse().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
        let p = period((2026, 11, 1), (2026, 11, 10));
        assert!(form_requires_past_raw(
            &["browser==Chrome".into(), "os==macOS".into()],
            false,
            CompareMode::None,
            p,
            tz,
            now,
            true,
        ));
        // One exact value, a property's too, reads aggregates (golden 51);
        // a `contains` does not.
        assert!(!form_requires_past_raw(
            &["prop:plan:is:pro".into()],
            false,
            CompareMode::None,
            p,
            tz,
            now,
            true,
        ));
        assert!(form_requires_past_raw(
            &["prop:plan:contains:pro".into()],
            false,
            CompareMode::None,
            p,
            tz,
            now,
            true,
        ));
        assert!(form_requires_past_raw(
            &[],
            true,
            CompareMode::None,
            p,
            tz,
            now,
            false, // foreign TZ breakdown
        ));
        // Matching-TZ overview/breakdown without filters: not raw.
        assert!(!form_requires_past_raw(
            &[],
            true,
            CompareMode::None,
            p,
            tz,
            now,
            true,
        ));
    }
}
