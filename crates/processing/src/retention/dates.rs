//! Pure calendar math and eligibility for CP night retention.

use chrono::{DateTime, Days, Duration, Months, NaiveDate, Utc};

/// Earliest remaining analytic day after trial / unpaid short retention: D−91 UTC.
pub fn trial_floor_targets(today: NaiveDate) -> (NaiveDate, NaiveDate) {
    let floor = today
        .checked_sub_days(Days::new(91))
        .expect("trial floor within NaiveDate");
    (floor, floor)
}

/// Paid TTL anticipation (K-34): raw `today − 13 months + 2 days`, agg `today − 25 months`.
pub fn paid_floor_targets(today: NaiveDate) -> (NaiveDate, NaiveDate) {
    let raw = today
        .checked_sub_months(Months::new(13))
        .and_then(|d| d.checked_add_days(Days::new(2)))
        .expect("paid raw floor within NaiveDate");
    let agg = today
        .checked_sub_months(Months::new(25))
        .expect("paid agg floor within NaiveDate");
    (raw, agg)
}

/// Floors only move up; `None` becomes `target`.
pub fn raise_floor(current: Option<NaiveDate>, target: NaiveDate) -> NaiveDate {
    match current {
        Some(existing) if existing >= target => existing,
        _ => target,
    }
}

/// Short (D−91) retention eligibility from `organization_billing_state`.
///
/// Trial and no-subscription states apply immediately. After cancel / past-due
/// stop / similar, ADR-0004 §2a keeps paid TTLs for 30 days from `unpaid_since`.
/// `internal` is treated as paid-like for long TTL (ticket 3-01 instruction).
pub fn is_short_retention(
    billing_state: &str,
    unpaid_since: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> bool {
    if matches!(billing_state, "trialing" | "none") {
        return true;
    }
    unpaid_since.is_some_and(|since| since <= now - Duration::days(30))
}

/// `maintenance_pause` rows with `job` in (`retention`, `all`) short-circuit the run.
pub fn retention_paused(jobs: impl IntoIterator<Item = impl AsRef<str>>) -> bool {
    jobs.into_iter()
        .any(|job| matches!(job.as_ref(), "retention" | "all"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn trial_floors_are_d_minus_91() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 7).expect("date");
        assert_eq!(
            trial_floor_targets(today),
            (
                NaiveDate::from_ymd_opt(2026, 9, 7).expect("raw"),
                NaiveDate::from_ymd_opt(2026, 9, 7).expect("agg"),
            )
        );
    }

    #[test]
    fn paid_floors_anticipate_ttl() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 7).expect("date");
        let (raw, agg) = paid_floor_targets(today);
        assert_eq!(raw, NaiveDate::from_ymd_opt(2025, 11, 9).expect("raw"));
        assert_eq!(agg, NaiveDate::from_ymd_opt(2024, 11, 7).expect("agg"));
    }

    #[test]
    fn raise_floor_only_upward() {
        let target = NaiveDate::from_ymd_opt(2026, 1, 1).expect("target");
        assert_eq!(raise_floor(None, target), target);
        assert_eq!(
            raise_floor(NaiveDate::from_ymd_opt(2025, 12, 1), target),
            target
        );
        let higher = NaiveDate::from_ymd_opt(2026, 2, 1).expect("higher");
        assert_eq!(raise_floor(Some(higher), target), higher);
    }

    #[test]
    fn short_retention_eligibility() {
        let now = Utc.with_ymd_and_hms(2026, 12, 7, 0, 0, 0).unwrap();
        assert!(is_short_retention("trialing", None, now));
        assert!(is_short_retention("none", None, now));
        assert!(!is_short_retention("active", None, now));
        assert!(!is_short_retention("internal", None, now));
        assert!(!is_short_retention("canceled", None, now));
        let recent = now - Duration::days(10);
        assert!(!is_short_retention("canceled", Some(recent), now));
        let aged = now - Duration::days(31);
        assert!(is_short_retention("canceled", Some(aged), now));
        assert!(is_short_retention("past_due", Some(aged), now));
    }

    #[test]
    fn pause_short_circuit() {
        assert!(retention_paused(["retention"]));
        assert!(retention_paused(["all"]));
        assert!(retention_paused(["reports", "retention"]));
        assert!(!retention_paused(["reports"]));
        assert!(!retention_paused(Vec::<&str>::new()));
    }
}
