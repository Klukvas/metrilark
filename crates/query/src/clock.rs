//! Controlled wall clock for report `now` (3-04, G-26 / test-hooks).
//!
//! Production always uses real time. Under feature `test-hooks` the harness may
//! pin the clock so period bounds, `until`, and `generated_at` are deterministic.
//! Without the feature the hook symbols are absent (`release-features`).

use chrono::{DateTime, SecondsFormat, Utc};

/// Wall time for report period rules and freshness comparisons.
pub fn now() -> DateTime<Utc> {
    #[cfg(feature = "test-hooks")]
    if let Some(fixed) = clock().lock().expect("report clock").as_ref() {
        return *fixed;
    }
    Utc::now()
}

/// An instant in a report answer: RFC 3339 in UTC with `Z`, fractional
/// seconds only when there are any (`generated_at`, `processed_until`,
/// `comparison.until`, `data_gaps[]`, series points).
pub fn report_instant(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

/// Pin (or clear) the report clock. Compiled only with `test-hooks`.
#[cfg(feature = "test-hooks")]
pub fn set_clock(fixed: Option<DateTime<Utc>>) {
    *clock().lock().expect("report clock") = fixed;
}

#[cfg(feature = "test-hooks")]
fn clock() -> &'static std::sync::Mutex<Option<DateTime<Utc>>> {
    use std::sync::{Mutex, OnceLock};
    static CLOCK: OnceLock<Mutex<Option<DateTime<Utc>>>> = OnceLock::new();
    CLOCK.get_or_init(|| Mutex::new(None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_without_pin_is_real() {
        let a = now();
        let b = Utc::now();
        assert!((b - a).num_seconds().abs() < 2);
    }

    #[cfg(feature = "test-hooks")]
    #[test]
    fn pinned_clock_overrides_now() {
        use chrono::TimeZone;
        let fixed = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
        set_clock(Some(fixed));
        assert_eq!(now(), fixed);
        set_clock(None);
        assert_ne!(now(), fixed);
    }
}
