//! Controlled wall clock for worker watermark / checkpoint (3-02 S6, N3-17).
//!
//! Production always uses real time. Under feature `test-hooks` the harness may
//! pin the clock so `processed_until` and checkpoint `written_at` are
//! deterministic for 3-07. Without the feature the hook symbols are absent
//! (G-26 / `release-features`).

use chrono::{DateTime, Utc};

/// Wall time for worker-derived watermarks and checkpoint write stamps.
pub fn now() -> DateTime<Utc> {
    #[cfg(feature = "test-hooks")]
    if let Some(fixed) = clock().lock().expect("worker clock").as_ref() {
        return *fixed;
    }
    Utc::now()
}

/// Prefer a pinned test clock over the journal `clock_timestamp()` for `T_k`.
pub fn override_or(pg_now: DateTime<Utc>) -> DateTime<Utc> {
    #[cfg(feature = "test-hooks")]
    if let Some(fixed) = clock().lock().expect("worker clock").as_ref() {
        return *fixed;
    }
    pg_now
}

/// Pin (or clear) the worker clock. Compiled only with `test-hooks`.
#[cfg(feature = "test-hooks")]
pub fn set_clock(fixed: Option<DateTime<Utc>>) {
    *clock().lock().expect("worker clock") = fixed;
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
    fn pinned_clock_overrides_pg_and_now() {
        use chrono::TimeZone;
        let fixed = Utc.with_ymd_and_hms(2026, 12, 2, 0, 0, 31).unwrap();
        set_clock(Some(fixed));
        assert_eq!(now(), fixed);
        assert_eq!(override_or(Utc::now()), fixed);
        set_clock(None);
        assert_ne!(override_or(Utc::now()), fixed);
    }
}
