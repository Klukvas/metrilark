//! When this process last loaded a control-plane record that a failed read
//! could later serve stale (a public record inside its hard deadline): request
//! loads, refreshes and background reads alike. Ingest's readiness follows it
//! (ADR-0001 §13, addendum of 2026-12-21): what the caches may still serve
//! after a failed read is bounded by [`STALE_IF_ERROR_TTL`] from the send of
//! the read that produced it, so the newest send bounds the whole cache.
//!
//! Lock-free: a load notes its send with one atomic max, readiness reads one
//! atomic. The tokio clock is monotonic, so a stepped wall clock moves
//! nothing, and tests drive it.
use crate::http::STALE_IF_ERROR_TTL;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::time::Instant;

/// No load has succeeded in this process yet.
const NEVER: u64 = 0;

#[derive(Debug)]
pub struct LastLoad {
    base: Instant,
    /// Nanoseconds from `base` to the newest send, plus one; [`NEVER`] before
    /// the first.
    newest: AtomicU64,
}

impl Default for LastLoad {
    fn default() -> Self {
        Self {
            base: Instant::now(),
            newest: AtomicU64::new(NEVER),
        }
    }
}

impl LastLoad {
    /// A load sent at `sent` succeeded. Loads end out of order: an older one
    /// ending later moves nothing.
    pub(super) fn note(&self, sent: Instant) {
        let since_base = sent.saturating_duration_since(self.base).as_nanos();
        let mark = u64::try_from(since_base)
            .unwrap_or(u64::MAX - 1)
            .saturating_add(1);
        self.newest.fetch_max(mark, Ordering::Relaxed);
    }

    /// Time since the send of the newest successful load; `None` before the
    /// first one.
    pub fn age(&self) -> Option<Duration> {
        match self.newest.load(Ordering::Relaxed) {
            NEVER => None,
            mark => {
                let sent = self.base + Duration::from_nanos(mark - 1);
                Some(Instant::now().saturating_duration_since(sent))
            }
        }
    }

    /// Whether what this process holds may still be served after a failed
    /// read: a load has succeeded, and its send is inside the stale-if-error
    /// horizon. A process that never loaded holds nothing.
    pub fn within_stale_horizon(&self) -> bool {
        within_stale_horizon(self.age())
    }
}

/// The rule itself, for an age read elsewhere: `None` (never loaded) is
/// outside, as is an age of [`STALE_IF_ERROR_TTL`] or more.
pub fn within_stale_horizon(age: Option<Duration>) -> bool {
    age.is_some_and(|age| age < STALE_IF_ERROR_TTL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_process_that_never_loaded_is_outside_the_horizon() {
        let last = LastLoad::default();
        assert_eq!(last.age(), None);
        assert!(!last.within_stale_horizon());
    }

    #[tokio::test(start_paused = true)]
    async fn the_horizon_ends_360_seconds_after_the_newest_send() {
        let last = LastLoad::default();
        tokio::time::advance(Duration::from_secs(5)).await;
        last.note(Instant::now());
        tokio::time::advance(STALE_IF_ERROR_TTL - Duration::from_millis(1)).await;
        assert!(last.within_stale_horizon());
        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(last.age(), Some(STALE_IF_ERROR_TTL));
        assert!(!last.within_stale_horizon());
    }

    #[tokio::test(start_paused = true)]
    async fn an_older_load_ending_later_does_not_shorten_the_horizon() {
        let last = LastLoad::default();
        let older = Instant::now();
        tokio::time::advance(Duration::from_secs(30)).await;
        last.note(Instant::now());
        last.note(older);
        assert_eq!(last.age(), Some(Duration::ZERO));
    }

    #[tokio::test(start_paused = true)]
    async fn a_send_at_the_base_instant_still_counts() {
        let last = LastLoad::default();
        last.note(last.base);
        assert_eq!(last.age(), Some(Duration::ZERO));
        assert!(last.within_stale_horizon());
    }
}
