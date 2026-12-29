//! Budgets of the Google sign-in: a window per network prefix for the start
//! and for the completion, and one for codes Google refused.
use super::{AuthRateLimiter, RateLimit, cache_key, prefix, rotate, take_window};
use std::{collections::VecDeque, net::IpAddr, sync::Mutex, time::Duration};

/// The same numbers as a login: per prefix in ten minutes and in an hour.
const TEN_MINUTES_LIMIT: usize = 10;
const HOUR_LIMIT: usize = 50;
const REFUSED_WINDOW: Duration = Duration::from_secs(60);
/// Honest users almost never send a refused code, so a hundred a minute is a
/// flood of made-up ones, spread over many networks. Past it no code is sent.
const REFUSED_LIMIT: usize = 100;

#[derive(Debug, Default)]
struct Refusals {
    at: VecDeque<Duration>,
    /// When the budget was last reported as spent.
    reported: Option<Duration>,
}
#[derive(Debug, Default)]
pub(super) struct RefusedGrants(Mutex<Refusals>);

impl RefusedGrants {
    fn check(&self, now: Duration) -> Result<(), RateLimit> {
        let mut refused = self.0.lock().expect("refused grants lock");
        refused.forget(now);
        match refused.at.front() {
            Some(oldest) if refused.at.len() >= REFUSED_LIMIT => Err(RateLimit {
                retry_after: *oldest + REFUSED_WINDOW - now,
                global: true,
            }),
            _ => Ok(()),
        }
    }
    /// True when this refusal closes the exchange. Under a lasting flood the
    /// window opens and closes again many times a minute; that is one report
    /// per window.
    fn record(&self, now: Duration) -> bool {
        let mut refused = self.0.lock().expect("refused grants lock");
        refused.forget(now);
        if refused.at.len() >= REFUSED_LIMIT {
            refused.at.pop_front();
        }
        refused.at.push_back(now);
        let is_reported = refused
            .reported
            .is_some_and(|at| now.saturating_sub(at) < REFUSED_WINDOW);
        let closes = refused.at.len() >= REFUSED_LIMIT && !is_reported;
        if closes {
            refused.reported = Some(now);
        }
        closes
    }
}
impl Refusals {
    fn forget(&mut self, now: Duration) {
        self.at
            .retain(|at| now.saturating_sub(*at) < REFUSED_WINDOW);
    }
}

impl AuthRateLimiter {
    pub fn check_google_start(&self, ip: IpAddr) -> Result<(), RateLimit> {
        self.google_at(b"google-start", ip, self.origin.elapsed())
    }
    pub fn check_google_complete(&self, ip: IpAddr) -> Result<(), RateLimit> {
        self.google_at(b"google-complete", ip, self.origin.elapsed())
    }
    /// Asked right before a code is sent to Google.
    pub fn check_google_grants(&self) -> Result<(), RateLimit> {
        self.refused_grants.check(self.origin.elapsed())
    }
    /// True when the refusal closes the sign-in for everyone and nobody has
    /// been told in this window: the caller reports it.
    #[must_use]
    pub fn record_google_refused_grant(&self) -> bool {
        self.refused_grants.record(self.origin.elapsed())
    }
    fn google_at(&self, bucket: &[u8], ip: IpAddr, now: Duration) -> Result<(), RateLimit> {
        let mut state = self.state.lock().expect("rate limiter lock");
        rotate(&mut state, now)?;
        let key = cache_key(&state.key, bucket, &prefix(ip));
        take_window(&state.entries, key, now, TEN_MINUTES_LIMIT, HOUR_LIMIT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_and_completion_have_their_own_prefix_windows() {
        let limits = AuthRateLimiter::new().expect("rng");
        let ip = "192.0.2.3".parse().expect("ip");
        let near = "192.0.2.250".parse().expect("ip");
        let other = "198.51.100.1".parse().expect("ip");
        for _ in 0..10 {
            limits
                .google_at(b"google-start", ip, Duration::ZERO)
                .expect("within the window");
        }
        let refused = limits
            .google_at(b"google-start", near, Duration::ZERO)
            .expect_err("same prefix");
        assert_eq!(refused.retry_after, Duration::from_secs(600));
        assert!(!refused.global);
        assert!(limits.check_google_complete(ip).is_ok());
        assert!(limits.check_google_start(other).is_ok());
    }

    #[test]
    fn refused_grants_close_the_exchange_for_everyone_until_they_age() {
        let refused = RefusedGrants::default();
        for _ in 0..REFUSED_LIMIT - 1 {
            assert!(!refused.record(Duration::ZERO));
        }
        assert!(refused.check(Duration::ZERO).is_ok());
        assert!(refused.record(Duration::from_secs(1)));
        let closed = refused.check(Duration::from_secs(10)).expect_err("closed");
        assert!(closed.global);
        assert_eq!(closed.retry_after, Duration::from_secs(50));
        assert!(refused.check(REFUSED_WINDOW).is_ok());
    }

    #[test]
    fn a_lasting_flood_is_reported_once_a_window() {
        let refused = RefusedGrants::default();
        // Three refusals a second: the budget is spent in 34 s and stays spent.
        let reports: Vec<_> = (0..540)
            .map(|index| Duration::from_millis(index * 1000 / 3))
            .filter(|at| refused.record(*at))
            .map(|at| at.as_secs())
            .collect();
        assert_eq!(reports, [33, 93, 153]);
    }
}
