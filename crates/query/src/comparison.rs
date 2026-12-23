//! Comparison side of a report: its echo, the actual intervals the gap list
//! and the `data_unavailable` verdict use, and the dates a side folds over
//! (metrics.md «Сравнение периодов», «Разрывы данных»).
//!
//! Shared by the report handlers and the golden harness (3-05 S6), so the
//! two cannot drift apart.

use crate::compare::PreviousPeriod;
use crate::gaps::Interval;
use crate::period::{Period, day_end_exclusive_utc, day_start_utc};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

/// `data.comparison`: the previous period, and `until` when it is cut.
pub fn comparison_echo(previous: &PreviousPeriod) -> Value {
    let mut block = json!({
        "from": previous.period.from.to_string(),
        "to": previous.period.to.to_string(),
    });
    if let Some(until) = previous.until {
        block["until"] = json!(crate::clock::report_instant(until));
    }
    block
}

/// Actual interval of a period: from its first local midnight to
/// min(end of its last day, `until`, `now`). `None` only when a local
/// midnight does not exist in `report_tz`.
pub fn actual_interval(
    period: Period,
    report_tz: Tz,
    until: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<Interval> {
    let start = day_start_utc(period.from, report_tz)?;
    let end = day_end_exclusive_utc(period.to, report_tz)?;
    let end = until.map_or(end, |cut| cut.min(end)).min(now);
    Some(Interval { start, end })
}

/// Actual interval of the previous period; none without a comparison or
/// with an incomplete baseline (nothing of it is read).
pub fn comparison_interval(
    previous: Option<&PreviousPeriod>,
    report_tz: Tz,
    now: DateTime<Utc>,
) -> Option<Interval> {
    previous
        .filter(|p| !p.incomplete_baseline)
        .and_then(|p| actual_interval(p.period, report_tz, p.until, now))
}

/// Every date of an inclusive period, in order.
pub fn period_dates(period: Period) -> Vec<NaiveDate> {
    period
        .from
        .iter_days()
        .take_while(|day| *day <= period.to)
        .collect()
}

/// One `errors[]` entry of the comparison block: the previous side is not
/// read, the current one stays (OpenAPI `ReportEnvelope.errors`).
pub fn comparison_error(code: &str, message: &str) -> Value {
    json!({ "code": code, "message": message, "block": "comparison" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn date(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, d).expect("date")
    }

    fn kyiv() -> Tz {
        "Europe/Kyiv".parse().expect("tz")
    }

    #[test]
    fn echo_carries_until_only_when_cut() {
        let full = PreviousPeriod {
            period: Period {
                from: date(9),
                to: date(10),
            },
            until: None,
            incomplete_baseline: false,
        };
        assert_eq!(
            comparison_echo(&full),
            json!({"from": "2026-11-09", "to": "2026-11-10"})
        );
        let until = Utc.with_ymd_and_hms(2026, 11, 10, 8, 0, 0).unwrap();
        let cut = PreviousPeriod {
            until: Some(until),
            ..full
        };
        assert_eq!(comparison_echo(&cut)["until"], "2026-11-10T08:00:00Z");
    }

    #[test]
    fn intervals_stop_at_until_and_now_and_skip_incomplete_baseline() {
        let now = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
        let today = Period {
            from: date(11),
            to: date(11),
        };
        let current = actual_interval(today, kyiv(), None, now).expect("interval");
        assert_eq!(
            current.start,
            Utc.with_ymd_and_hms(2026, 11, 10, 22, 0, 0).unwrap()
        );
        assert_eq!(current.end, now, "today ends at now");

        let until = Utc.with_ymd_and_hms(2026, 11, 10, 10, 0, 0).unwrap();
        let previous = PreviousPeriod {
            period: Period {
                from: date(10),
                to: date(10),
            },
            until: Some(until),
            incomplete_baseline: false,
        };
        let prev = comparison_interval(Some(&previous), kyiv(), now).expect("previous");
        assert_eq!(prev.end, until);
        let incomplete = PreviousPeriod {
            incomplete_baseline: true,
            ..previous
        };
        assert_eq!(comparison_interval(Some(&incomplete), kyiv(), now), None);
        assert_eq!(comparison_interval(None, kyiv(), now), None);
    }

    #[test]
    fn period_dates_are_inclusive() {
        let dates = period_dates(Period {
            from: date(9),
            to: date(11),
        });
        assert_eq!(dates, vec![date(9), date(10), date(11)]);
    }
}
