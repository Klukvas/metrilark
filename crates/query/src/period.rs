//! Report period rules (metrics.md «Периоды и timezone», OpenAPI `FromQuery`).

use crate::error::ReportReject;
use chrono::{DateTime, Days, Duration, NaiveDate, Utc};
use chrono_tz::Tz;

/// Inclusive calendar period in the report timezone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

/// Maximum inclusive length: 762 days (25 months of paid aggregate retention).
pub const MAX_PERIOD_DAYS: i64 = 762;

impl Period {
    pub fn day_count(self) -> i64 {
        (self.to - self.from).num_days() + 1
    }
}

/// Parse `YYYY-MM-DD` into a calendar date.
pub fn parse_date(raw: &str, path: &'static str) -> Result<NaiveDate, ReportReject> {
    NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .map_err(|_| ReportReject::field(path, "invalid_format"))
}

/// Today's calendar date in `tz` at `now`.
pub fn local_today(now: DateTime<Utc>, tz: Tz) -> NaiveDate {
    now.with_timezone(&tz).date_naive()
}

/// Validate `[from, to]` without retention floors (floors — later slice / Q2).
pub fn validate_period(
    from: NaiveDate,
    to: NaiveDate,
    report_tz: Tz,
    now: DateTime<Utc>,
) -> Result<Period, ReportReject> {
    if from > to {
        return Err(ReportReject::field("query.from", "from_after_to"));
    }
    let period = Period { from, to };
    if period.day_count() > MAX_PERIOD_DAYS {
        return Err(ReportReject::field("query.from", "period_too_long"));
    }
    let today = local_today(now, report_tz);
    if from > today {
        return Err(ReportReject::field("query.from", "period_in_future"));
    }
    Ok(period)
}

/// `history_not_retained` when `from` is earlier than `agg_floor` (NULL → skip).
pub fn check_agg_floor(period: Period, agg_floor: Option<NaiveDate>) -> Result<(), ReportReject> {
    let Some(floor) = agg_floor else {
        return Ok(());
    };
    if period.from < floor {
        let allowed_from = (floor <= period.to).then_some(floor);
        return Err(ReportReject::history_not_retained(allowed_from, period.to));
    }
    Ok(())
}

/// `raw_not_retained` for a raw-reading path when `from` is earlier than floor.
pub fn check_raw_floor(period: Period, raw_floor: Option<NaiveDate>) -> Result<(), ReportReject> {
    let Some(floor) = raw_floor else {
        return Ok(());
    };
    if period.from < floor {
        let allowed_from = (floor <= period.to).then_some(floor);
        return Err(ReportReject::raw_not_retained(allowed_from, period.to));
    }
    Ok(())
}

/// Whether the period includes "today" in the report timezone.
pub fn is_current_interval_incomplete(period: Period, report_tz: Tz, now: DateTime<Utc>) -> bool {
    let today = local_today(now, report_tz);
    period.from <= today && today <= period.to
}

/// Parse an IANA zone already canonicalized by the allow-list.
pub fn parse_tz(name: &str) -> Result<Tz, ReportReject> {
    name.parse::<Tz>()
        .map_err(|_| ReportReject::field("query.timezone", "timezone_unsupported"))
}

/// Shift a date by `n` days (negative allowed).
pub fn shift_days(date: NaiveDate, n: i64) -> Option<NaiveDate> {
    if n >= 0 {
        date.checked_add_days(Days::new(n as u64))
    } else {
        date.checked_sub_days(Days::new((-n) as u64))
    }
}

/// Start of local calendar day `date` in `tz`, as UTC.
pub fn day_start_utc(date: NaiveDate, tz: Tz) -> Option<DateTime<Utc>> {
    date.and_hms_opt(0, 0, 0)?
        .and_local_timezone(tz)
        .single()
        .map(|local| local.with_timezone(&Utc))
}

/// Exclusive end of local calendar day `date` in `tz` (= start of next day).
pub fn day_end_exclusive_utc(date: NaiveDate, tz: Tz) -> Option<DateTime<Utc>> {
    let next = date.checked_add_days(Days::new(1))?;
    day_start_utc(next, tz)
}

/// Clamp helper used by comparison `until` on an incomplete "today".
pub fn elapsed_into_local_day(now: DateTime<Utc>, today: NaiveDate, tz: Tz) -> Option<Duration> {
    let start = day_start_utc(today, tz)?;
    Some(now.signed_duration_since(start))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn kyiv() -> Tz {
        "Europe/Kyiv".parse().unwrap()
    }

    fn now_fixed() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()
    }

    #[test]
    fn from_after_to() {
        let err = validate_period(
            NaiveDate::from_ymd_opt(2026, 11, 12).unwrap(),
            NaiveDate::from_ymd_opt(2026, 11, 10).unwrap(),
            kyiv(),
            now_fixed(),
        )
        .expect_err("order");
        assert_eq!(err, ReportReject::field("query.from", "from_after_to"));
    }

    #[test]
    fn period_too_long() {
        let from = NaiveDate::from_ymd_opt(2024, 1, 1).unwrap();
        let to = from + Days::new(MAX_PERIOD_DAYS as u64);
        let err = validate_period(from, to, kyiv(), now_fixed()).expect_err("long");
        assert_eq!(err, ReportReject::field("query.from", "period_too_long"));
    }

    #[test]
    fn period_in_future() {
        let err = validate_period(
            NaiveDate::from_ymd_opt(2026, 11, 12).unwrap(),
            NaiveDate::from_ymd_opt(2026, 11, 12).unwrap(),
            kyiv(),
            now_fixed(),
        )
        .expect_err("future");
        assert_eq!(err, ReportReject::field("query.from", "period_in_future"));
    }

    #[test]
    fn to_after_today_is_ok() {
        let period = validate_period(
            NaiveDate::from_ymd_opt(2026, 11, 10).unwrap(),
            NaiveDate::from_ymd_opt(2026, 11, 20).unwrap(),
            kyiv(),
            now_fixed(),
        )
        .expect("to may be after today");
        assert_eq!(period.day_count(), 11);
        assert!(is_current_interval_incomplete(period, kyiv(), now_fixed()));
    }

    #[test]
    fn history_floor_without_allowed_when_entirely_before() {
        let period = Period {
            from: NaiveDate::from_ymd_opt(2024, 1, 1).unwrap(),
            to: NaiveDate::from_ymd_opt(2024, 1, 31).unwrap(),
        };
        let floor = NaiveDate::from_ymd_opt(2024, 2, 1).unwrap();
        let err = check_agg_floor(period, Some(floor)).expect_err("floor");
        assert_eq!(err, ReportReject::history_not_retained(None, period.to));
    }

    #[test]
    fn history_floor_with_allowed_period() {
        let period = Period {
            from: NaiveDate::from_ymd_opt(2024, 1, 1).unwrap(),
            to: NaiveDate::from_ymd_opt(2024, 3, 1).unwrap(),
        };
        let floor = NaiveDate::from_ymd_opt(2024, 2, 1).unwrap();
        let err = check_agg_floor(period, Some(floor)).expect_err("floor");
        assert_eq!(
            err,
            ReportReject::history_not_retained(Some(floor), period.to)
        );
    }
}
