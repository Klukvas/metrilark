//! Previous-period bounds (metrics.md «Сравнение периодов»).

use crate::period::{Period, day_start_utc, local_today, shift_days};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareMode {
    None,
    PreviousPeriod,
}

impl CompareMode {
    pub fn parse(raw: Option<&str>) -> Result<Self, crate::error::ReportReject> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None | Some("none") => Ok(Self::None),
            Some("previous_period") => Ok(Self::PreviousPeriod),
            Some(_) => Err(crate::error::ReportReject::field(
                "query.compare",
                "invalid_format",
            )),
        }
    }
}

/// Previous inclusive period and optional `until` cut for an incomplete today.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviousPeriod {
    pub period: Period,
    /// Exclusive UTC cut inside the paired "today − n" day when current includes today.
    pub until: Option<DateTime<Utc>>,
    /// Whole previous baseline is before the project's first analytic day.
    pub incomplete_baseline: bool,
}

/// Build `[from − n, from − 1]` for an `n`-day period; set `until` when today is in range.
pub fn previous_period(
    current: Period,
    report_tz: Tz,
    now: DateTime<Utc>,
    first_analytic_date: Option<NaiveDate>,
) -> Option<PreviousPeriod> {
    previous_period_by(
        current,
        local_today(now, report_tz),
        |day| day_start_utc(day, report_tz),
        now,
        first_analytic_date,
    )
}

/// [`previous_period`] on given day boundaries: `today` is the date that
/// contains `now`, `day_start` the first instant of a date. In the project
/// timezone they are the analytic days of the timezone history, so the
/// elapsed time of «today» and the paired day's bounds follow it
/// (metrics.md «Разрывы данных», «если отчёт идёт в timezone проекта»).
pub fn previous_period_by(
    current: Period,
    today: NaiveDate,
    day_start: impl Fn(NaiveDate) -> Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    first_analytic_date: Option<NaiveDate>,
) -> Option<PreviousPeriod> {
    let n = current.day_count();
    let prev_from = shift_days(current.from, -n)?;
    let prev_to = shift_days(current.from, -1)?;
    let period = Period {
        from: prev_from,
        to: prev_to,
    };
    let incomplete_baseline = first_analytic_date.is_some_and(|first| prev_from < first);
    if incomplete_baseline {
        return Some(PreviousPeriod {
            period,
            until: None,
            incomplete_baseline: true,
        });
    }
    let until = if current.from <= today && today <= current.to {
        let paired = shift_days(today, -n)?;
        let elapsed = now.signed_duration_since(day_start(today)?);
        let paired_start = day_start(paired)?;
        let paired_end = day_start(paired.succ_opt()?)?;
        Some((paired_start + elapsed).min(paired_end))
    } else {
        None
    };
    Some(PreviousPeriod {
        period,
        until,
        incomplete_baseline: false,
    })
}

/// Relative change `(cur − prev) / prev` as a rational rounded later by `values`.
pub fn relative_change(cur: i128, prev: i128) -> Option<(i128, i128)> {
    if prev == 0 {
        None
    } else {
        Some((cur - prev, prev))
    }
}

/// Absolute change in the same unit (fractions: 0.05 = 5 pp).
pub fn absolute_change(cur: i128, prev: i128) -> i128 {
    cur - prev
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn previous_of_one_day() {
        let current = Period {
            from: NaiveDate::from_ymd_opt(2026, 11, 10).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 11, 10).unwrap(),
        };
        let now = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
        let tz: Tz = "Europe/Kyiv".parse().unwrap();
        let prev = previous_period(current, tz, now, None).expect("prev");
        assert_eq!(
            prev.period,
            Period {
                from: NaiveDate::from_ymd_opt(2026, 11, 9).unwrap(),
                to: NaiveDate::from_ymd_opt(2026, 11, 9).unwrap(),
            }
        );
        assert!(prev.until.is_none());
        assert!(!prev.incomplete_baseline);
    }

    #[test]
    fn incomplete_today_sets_until() {
        let current = Period {
            from: NaiveDate::from_ymd_opt(2026, 11, 11).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 11, 11).unwrap(),
        };
        let now = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
        let tz: Tz = "Etc/UTC".parse().unwrap();
        let prev = previous_period(current, tz, now, None).expect("prev");
        assert_eq!(
            prev.period.from,
            NaiveDate::from_ymd_opt(2026, 11, 10).unwrap()
        );
        let until = prev.until.expect("until");
        assert_eq!(until, Utc.with_ymd_and_hms(2026, 11, 10, 10, 0, 0).unwrap());
    }

    #[test]
    fn incomplete_baseline_when_before_first_day() {
        let current = Period {
            from: NaiveDate::from_ymd_opt(2026, 3, 2).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 3, 2).unwrap(),
        };
        let now = Utc.with_ymd_and_hms(2026, 3, 10, 12, 0, 0).unwrap();
        let tz: Tz = "Etc/UTC".parse().unwrap();
        // Previous is 2026-03-01; first analytic day is 2026-03-02 → incomplete.
        let first = NaiveDate::from_ymd_opt(2026, 3, 2).unwrap();
        let prev = previous_period(current, tz, now, Some(first)).expect("prev");
        assert!(prev.incomplete_baseline);
        assert!(prev.until.is_none());
    }

    #[test]
    fn relative_change_none_on_zero_baseline() {
        assert!(relative_change(10, 0).is_none());
        assert_eq!(relative_change(15, 10), Some((5, 10)));
        assert_eq!(absolute_change(3, 1), 2);
    }
}
