//! Watermark freshness / completeness (metrics.md «Закрытый период»).

use crate::period::{Period, day_end_exclusive_utc, is_current_interval_incomplete};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use metrilark_ingestion::time::TimezoneHistory;

/// `ReportEnvelope.freshness`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Freshness {
    pub processed_until: DateTime<Utc>,
    pub is_complete: bool,
    /// `period.is_current_interval_incomplete`: «today» lies in the period,
    /// by the same day boundaries that close it.
    pub current_interval_incomplete: bool,
}

/// Build freshness from the checkpoint watermark.
///
/// When the report timezone matches the project, day closure uses
/// [`TimezoneHistory`] (ADR-0006 §6 / ADR-0002). Otherwise the exclusive end
/// is local midnight after `to` in the report timezone.
pub fn freshness(
    processed_until: DateTime<Utc>,
    period: Period,
    report_tz: Tz,
    now: DateTime<Utc>,
) -> Freshness {
    freshness_with_history(processed_until, period, report_tz, now, None)
}

/// Same as [`freshness`], with optional project timezone history for matching TZ.
pub fn freshness_with_history(
    processed_until: DateTime<Utc>,
    period: Period,
    report_tz: Tz,
    now: DateTime<Utc>,
    history: Option<&TimezoneHistory>,
) -> Freshness {
    let incomplete_today = if let Some(history) = history {
        let today = history.analytic_date_at(now);
        period.from <= today && today <= period.to
    } else {
        is_current_interval_incomplete(period, report_tz, now)
    };
    let end = match history {
        Some(history) => history.day_end_exclusive(period.to),
        None => day_end_exclusive_utc(period.to, report_tz),
    };
    let closed = end.is_some_and(|e| processed_until >= e);
    Freshness {
        processed_until,
        is_complete: closed && !incomplete_today,
        current_interval_incomplete: incomplete_today,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use chrono_tz::Tz;

    fn utc() -> Tz {
        "Etc/UTC".parse().unwrap()
    }

    #[test]
    fn today_never_complete() {
        use chrono::NaiveDate;
        let period = Period {
            from: NaiveDate::from_ymd_opt(2026, 11, 11).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 11, 11).unwrap(),
        };
        let now = Utc.with_ymd_and_hms(2026, 11, 11, 15, 0, 0).unwrap();
        let f = freshness(now, period, utc(), now);
        assert!(!f.is_complete);
    }

    #[test]
    fn yesterday_incomplete_until_watermark_catches_midnight() {
        use chrono::NaiveDate;
        let period = Period {
            from: NaiveDate::from_ymd_opt(2026, 11, 10).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 11, 10).unwrap(),
        };
        let now = Utc.with_ymd_and_hms(2026, 11, 11, 0, 30, 0).unwrap();
        let midnight = Utc.with_ymd_and_hms(2026, 11, 11, 0, 0, 0).unwrap();
        let lagging = freshness(midnight - chrono::Duration::seconds(1), period, utc(), now);
        assert!(!lagging.is_complete);
        let caught = freshness(midnight, period, utc(), now);
        assert!(caught.is_complete);
    }

    #[test]
    fn history_closes_long_day_after_switch() {
        use chrono::NaiveDate;
        // UTC → America/New_York at 2026-11-12 00:00Z: day 12.11 ends 13.11 05:00Z.
        let utc_z: Tz = "UTC".parse().unwrap();
        let ny: Tz = "America/New_York".parse().unwrap();
        let switch = Utc.with_ymd_and_hms(2026, 11, 12, 0, 0, 0).unwrap();
        let history = TimezoneHistory::from_switches(ny, [(utc_z, switch)]);
        let period = Period {
            from: NaiveDate::from_ymd_opt(2026, 11, 12).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 11, 12).unwrap(),
        };
        let now = Utc.with_ymd_and_hms(2026, 11, 14, 0, 0, 0).unwrap();
        let end = history.day_end_exclusive(period.to).expect("end");
        assert_eq!(end, Utc.with_ymd_and_hms(2026, 11, 13, 5, 0, 0).unwrap());
        let early = freshness_with_history(
            end - chrono::Duration::seconds(1),
            period,
            ny,
            now,
            Some(&history),
        );
        assert!(!early.is_complete);
        let done = freshness_with_history(end, period, ny, now, Some(&history));
        assert!(done.is_complete);
    }
}
