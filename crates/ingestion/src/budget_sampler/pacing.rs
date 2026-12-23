//! Pacing of the leader loop (2-01 S6, review round 1).
//!
//! * Catch-up: a cycle that stopped at its row/byte limit while readable
//!   rows (`txid < h`) remained is followed at once by the next cycle, not
//!   after the 5 s tick, for at most [`CATCH_UP_BOUND`] in a row. Every cycle
//!   is its own short write transaction and publishes the snapshot; the bound
//!   keeps the key tasks, the audit and the next tick from starving.
use std::time::Duration;
use tokio::time::Instant;

/// Longest run of back-to-back catch-up cycles within one tick.
pub const CATCH_UP_BOUND: Duration = Duration::from_secs(20);

/// First wait after a failed startup recount, doubled up to
/// [`RECOUNT_BACKOFF_MAX`] and reset after a successful recount.
pub const RECOUNT_BACKOFF_MIN: Duration = Duration::from_secs(5);
/// Cap of the startup-recount backoff.
pub const RECOUNT_BACKOFF_MAX: Duration = Duration::from_secs(60);

/// True when the next cycle should run without waiting for the tick.
pub fn catch_up(truncated: bool, started: Instant, now: Instant) -> bool {
    truncated && now.saturating_duration_since(started) < CATCH_UP_BOUND
}

/// Next wait after another failed startup recount.
pub fn next_recount_backoff(current: Duration) -> Duration {
    current
        .saturating_mul(2)
        .clamp(RECOUNT_BACKOFF_MIN, RECOUNT_BACKOFF_MAX)
}

#[cfg(test)]
mod tests {
    use super::{CATCH_UP_BOUND, RECOUNT_BACKOFF_MIN, catch_up, next_recount_backoff};
    use std::time::Duration;
    use tokio::time::Instant;

    #[test]
    fn catch_up_runs_only_for_a_truncated_cycle_within_the_bound() {
        let start = Instant::now();
        assert!(catch_up(true, start, start));
        assert!(catch_up(
            true,
            start,
            start + CATCH_UP_BOUND - Duration::from_millis(1)
        ));
        assert!(!catch_up(true, start, start + CATCH_UP_BOUND));
        assert!(
            !catch_up(false, start, start),
            "caught up: wait for the tick"
        );
    }

    #[test]
    fn recount_backoff_doubles_from_five_seconds_to_a_minute() {
        assert_eq!(next_recount_backoff(Duration::ZERO), RECOUNT_BACKOFF_MIN);
        let mut delay = RECOUNT_BACKOFF_MIN;
        let mut seen = vec![delay];
        for _ in 0..6 {
            delay = next_recount_backoff(delay);
            seen.push(delay);
        }
        assert_eq!(
            seen,
            vec![
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(20),
                Duration::from_secs(40),
                Duration::from_secs(60),
                Duration::from_secs(60),
                Duration::from_secs(60),
            ]
        );
    }
}
