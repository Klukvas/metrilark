//! Moments the billing rules compute (ADR-0004 п. 2, 2а, 10; ADR-0007 п. 15).

use chrono::{DateTime, Datelike, Months, NaiveTime, TimeDelta, Utc};

/// TTL of the plan cache in ingestion: a new stop point applies within it.
pub const PLAN_CACHE_TTL: TimeDelta = TimeDelta::seconds(60);
/// Auto-deletion is due this long after the base of the unpaid cycle.
pub const AUTO_DELETION_AFTER: TimeDelta = TimeDelta::days(90);
/// The day-60 letter precedes auto-deletion by at least this much.
pub const AUTO_DELETION_NOTICE: TimeDelta = TimeDelta::days(30);
/// `past_due` keeps ingestion open this long from `past_due_since`.
pub const PAST_DUE_GRACE: TimeDelta = TimeDelta::days(14);
/// Paid retention survives the end of a subscription this long (ADR-0008 п. 1).
pub const RETENTION_GRACE: TimeDelta = TimeDelta::days(30);

const HOUR_SECONDS: i64 = 3_600;

/// The two moments of a `plan_version` (решение 0-22, К-38).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionStart {
    /// Hour of the tariff version stamped on events and ledger rows.
    pub effective_from: DateTime<Utc>,
    /// When admission takes the new Q, stop point and tolerance.
    pub limits_effective_at: DateTime<Utc>,
}

/// An upgrade applies its limits now; its tariff version starts at the first
/// hour at least [`PLAN_CACHE_TTL`] away, so two ingestion instances with
/// caches of different age stamp one hour with one version.
pub fn upgrade_start(now: DateTime<Utc>) -> VersionStart {
    VersionStart {
        effective_from: hour_ceiling(now + PLAN_CACHE_TTL),
        limits_effective_at: now,
    }
}

/// The first version of an organization that has none yet (a paid plan
/// bought without a trial) applies its limits now and its tariff from the
/// start of the current hour. Without a version every event of this hour was
/// refused, so no event of it carries another version: the one-hour-one-version
/// rule of [`upgrade_start`] holds without waiting for the next hour.
pub fn first_paid_start(now: DateTime<Utc>) -> VersionStart {
    VersionStart {
        effective_from: hour_floor(now),
        limits_effective_at: now,
    }
}

/// A downgrade starts both moments with the next quota window. `None` only
/// past the last date chrono represents.
pub fn downgrade_start(now: DateTime<Utc>) -> Option<VersionStart> {
    let start = next_window_start(now)?;
    Some(VersionStart {
        effective_from: start,
        limits_effective_at: start,
    })
}

/// Start of the next quota window: the next calendar month, UTC.
pub fn next_window_start(now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let first = now.date_naive().with_day(1)?;
    let next = first.checked_add_months(Months::new(1))?;
    Some(next.and_time(NaiveTime::MIN).and_utc())
}

/// "Not before" moment of auto-deletion (`Subscription.auto_deletion_at`).
///
/// Base = max(`unpaid_since`, `data_kept_at`). Once the day-60 letter of
/// this cycle went out (`autodelete_warned_at ≥ base`), deletion waits at
/// least [`AUTO_DELETION_NOTICE`] after it: a late letter moves the date. A
/// letter of an earlier cycle does not count. `None` while the organization
/// is not unpaid.
pub fn auto_deletion_at(
    unpaid_since: Option<DateTime<Utc>>,
    data_kept_at: Option<DateTime<Utc>>,
    autodelete_warned_at: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    let unpaid_since = unpaid_since?;
    let base = data_kept_at.map_or(unpaid_since, |kept| kept.max(unpaid_since));
    let by_base = base + AUTO_DELETION_AFTER;
    Some(match autodelete_warned_at {
        Some(warned) if warned >= base => by_base.max(warned + AUTO_DELETION_NOTICE),
        _ => by_base,
    })
}

fn hour_floor(at: DateTime<Utc>) -> DateTime<Utc> {
    let seconds = at.timestamp();
    let floor = seconds - seconds.rem_euclid(HOUR_SECONDS);
    DateTime::from_timestamp(floor, 0).unwrap_or(DateTime::<Utc>::MIN_UTC)
}

fn hour_ceiling(at: DateTime<Utc>) -> DateTime<Utc> {
    let seconds = at.timestamp();
    let on_the_hour = seconds.rem_euclid(HOUR_SECONDS) == 0 && at.timestamp_subsec_nanos() == 0;
    if on_the_hour {
        return at;
    }
    let floor = seconds - seconds.rem_euclid(HOUR_SECONDS);
    DateTime::from_timestamp(floor + HOUR_SECONDS, 0).unwrap_or(DateTime::<Utc>::MAX_UTC)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("test timestamp")
            .with_timezone(&Utc)
    }

    #[test]
    fn effective_from_upgrade_needs_60s() {
        let rows = [
            ("2026-12-10T10:00:00Z", "2026-12-10T11:00:00Z"),
            ("2026-12-10T10:58:59Z", "2026-12-10T11:00:00Z"),
            // Exactly 60 s before the hour is enough.
            ("2026-12-10T10:59:00Z", "2026-12-10T11:00:00Z"),
            ("2026-12-10T10:59:00.001Z", "2026-12-10T12:00:00Z"),
            ("2026-12-10T10:59:30Z", "2026-12-10T12:00:00Z"),
            ("2026-12-31T23:59:30Z", "2027-01-01T01:00:00Z"),
        ];
        for (now, effective_from) in rows {
            let start = upgrade_start(at(now));
            assert_eq!(start.effective_from, at(effective_from), "{now}");
            assert_eq!(start.limits_effective_at, at(now), "{now}");
            assert!(start.effective_from - at(now) >= PLAN_CACHE_TTL, "{now}");
        }
    }

    #[test]
    fn first_paid_version_starts_this_hour() {
        let rows = [
            ("2026-12-10T10:59:30Z", "2026-12-10T10:00:00Z"),
            ("2026-12-10T10:00:00Z", "2026-12-10T10:00:00Z"),
            ("2026-12-10T10:00:00.001Z", "2026-12-10T10:00:00Z"),
            ("2026-12-10T10:59:59.999Z", "2026-12-10T10:00:00Z"),
            ("2027-01-01T00:00:01Z", "2027-01-01T00:00:00Z"),
        ];
        for (now, effective_from) in rows {
            let start = first_paid_start(at(now));
            assert_eq!(start.effective_from, at(effective_from), "{now}");
            assert_eq!(start.limits_effective_at, at(now), "{now}");
            // The same instant as an upgrade keeps the next-hour rule.
            assert!(upgrade_start(at(now)).effective_from > start.effective_from);
        }
    }

    #[test]
    fn downgrade_starts_with_the_next_window() {
        let rows = [
            ("2026-12-10T10:00:00Z", "2027-01-01T00:00:00Z"),
            ("2026-01-31T23:59:59Z", "2026-02-01T00:00:00Z"),
            ("2026-02-01T00:00:00Z", "2026-03-01T00:00:00Z"),
        ];
        for (now, start) in rows {
            let version = downgrade_start(at(now)).expect("representable");
            assert_eq!(version.effective_from, at(start), "{now}");
            assert_eq!(version.limits_effective_at, at(start), "{now}");
        }
    }

    #[test]
    fn auto_deletion_at_table() {
        let base = at("2026-09-01T00:00:00Z");
        let day = |days: i64| base + TimeDelta::days(days);
        let rows = [
            // (unpaid_since, data_kept_at, warned, expected)
            (None, None, None, None),
            (None, Some(day(5)), Some(day(60)), None),
            (Some(base), None, None, Some(day(90))),
            // "Keep data" restarts the count.
            (Some(base), Some(day(10)), None, Some(day(100))),
            (Some(base), Some(day(-10)), None, Some(day(90))),
            // Letter on day 60: deletion stays on day 90.
            (Some(base), None, Some(day(60)), Some(day(90))),
            // Late letter on day 85: no deletion before day 115.
            (Some(base), None, Some(day(85)), Some(day(115))),
            // Letter of an earlier cycle does not count.
            (Some(base), None, Some(day(-1)), Some(day(90))),
            (Some(base), Some(day(10)), Some(day(5)), Some(day(100))),
            // Letter of the restarted cycle, sent late.
            (Some(base), Some(day(10)), Some(day(95)), Some(day(125))),
        ];
        for (unpaid, kept, warned, expected) in rows {
            assert_eq!(
                auto_deletion_at(unpaid, kept, warned),
                expected,
                "{unpaid:?} {kept:?} {warned:?}"
            );
        }
    }
}
