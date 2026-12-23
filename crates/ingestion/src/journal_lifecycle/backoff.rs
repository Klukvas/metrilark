//! Retries of known server refusals (55P03 lock_timeout, 40P01 deadlock):
//! at most five, pauses 1/2/4/8/16 s ±20 %, and only while the pause and the
//! step still fit the remaining absolute budget. Never a new lease.
use super::timings::LifecycleTimings;
use chrono::{DateTime, Duration as Span, Utc};
use std::hash::BuildHasher;
use std::time::Duration;

/// Jitter in [-20 %, +20 %] of `base`, from a per-process random hasher.
pub fn jittered(base: Duration, salt: u64) -> Duration {
    let unit = std::collections::hash_map::RandomState::new().hash_one(salt) % 401;
    let permille = 800 + unit;
    base * u32::try_from(permille).unwrap_or(1000) / 1000
}

/// The pause before retry `attempt` (0-based) if it and `step` fit before
/// `deadline`; None: no retry (budget or count exhausted).
pub fn next_pause(
    timings: &LifecycleTimings,
    attempt: usize,
    now: DateTime<Utc>,
    step: Duration,
    deadline: DateTime<Utc>,
    salt: u64,
) -> Option<Duration> {
    let pause = jittered(timings.retry_pause(attempt)?, salt);
    let end = now + Span::from_std(pause + step).ok()?;
    (end <= deadline).then_some(pause)
}

/// SQLSTATEs that a retry may resolve.
pub fn retryable(sqlstate: Option<&str>) -> bool {
    matches!(sqlstate, Some("55P03" | "40P01"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("time")
            .with_timezone(&Utc)
    }

    #[test]
    fn jitter_stays_within_twenty_percent() {
        for salt in 0..500 {
            let d = jittered(Duration::from_secs(10), salt);
            assert!(
                d >= Duration::from_secs(8) && d <= Duration::from_secs(12),
                "{d:?}"
            );
        }
    }

    #[test]
    fn retries_only_inside_the_remaining_budget() {
        let t = LifecycleTimings::PRODUCTION;
        let now = at("2026-11-17T09:06:00Z");
        let step = Duration::from_secs(1);
        assert!(next_pause(&t, 0, now, step, now + Span::seconds(60), 1).is_some());
        assert_eq!(
            next_pause(&t, 4, now, step, now + Span::seconds(10), 1),
            None,
            "16 s pause does not fit"
        );
        assert_eq!(
            next_pause(&t, 5, now, step, now + Span::hours(1), 1),
            None,
            "at most five retries"
        );
        assert!(next_pause(&t, 4, now, step, now + Span::seconds(30), 1).is_some());
        assert!(retryable(Some("55P03")) && retryable(Some("40P01")));
        assert!(!retryable(Some("57014")) && !retryable(None));
    }
}
