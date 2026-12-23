//! Product timings of the key partition lifecycle (ADR-0001 §5, §7).
//!
//! W, the 5 min guard, the leaf width and the 72/48 h margins are never
//! scaled: E5 makes leaves due with past hours. Only a `test-hooks` build may
//! shorten the dispatch/round/DETACH/short/standby budgets and the retry
//! pauses, outside production (G-26), and every receipt says so.
use std::time::Duration;

/// Read only by a `test-hooks` build.
#[cfg(feature = "test-hooks")]
pub const SCALE_ENV: &str = "METRILARK_TEST_LIFECYCLE_SCALE_PERMILLE";

/// Fixed retry pauses before the ±20 % jitter (at most five retries).
pub const RETRY_PAUSES_S: [u64; 5] = [1, 2, 4, 8, 16];

/// The late replay probe is this fraction of the standby budget (60 s / 12 = 5 s).
const REPLAY_PROBE_PARTS: u32 = 12;

/// Floor of the SQL witness timeout and of the native actor budget: a
/// readback past its deadline still gets this long, never zero.
pub const READBACK_FLOOR: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LifecycleTimings {
    /// One scheduler pass.
    pub tick: Duration,
    /// Healthy dispatch after due, queue and the previous round included.
    pub dispatch: Duration,
    /// One global round of both due leaves.
    pub round: Duration,
    /// One DETACH CONCURRENTLY wait (two per round).
    pub detach_window: Duration,
    /// Everything else in the round: catalog, FINALIZE, retries, DROP, COMMIT, readbacks.
    pub short: Duration,
    /// Standby confirmation after the round.
    pub standby: Duration,
    /// Forward work stops this long before the nearest due.
    pub forward_yield: Duration,
    /// 1000 = product; a smaller value only in a `test-hooks` build.
    pub scale_permille: u32,
}

impl LifecycleTimings {
    pub const PRODUCTION: Self = Self {
        tick: Duration::from_secs(1),
        dispatch: Duration::from_secs(60),
        round: Duration::from_secs(25 * 60),
        detach_window: Duration::from_secs(11 * 60),
        short: Duration::from_secs(3 * 60),
        standby: Duration::from_secs(60),
        forward_yield: Duration::from_secs(2 * 60),
        scale_permille: 1000,
    };

    /// One standby replay probe once `standby_end` has passed: 5 s of the
    /// 60 s standby budget, scaled with it. A healthy standby answers
    /// `pg_last_wal_replay_lsn()` in milliseconds and 5 s still covers a
    /// reconnect of the single standby session, while a frozen standby can
    /// hold a pass only this long: well inside the 60 s dispatch of a pair
    /// that becomes due meanwhile and the 2 min forward yield.
    pub fn replay_probe(&self) -> Duration {
        self.standby / REPLAY_PROBE_PARTS
    }

    /// Timeout of one SQL witness read (either node): a paused or unreachable
    /// node must not hang the round.
    pub fn witness_timeout(&self) -> Duration {
        self.standby.max(READBACK_FLOOR)
    }

    /// Budget of one native actor run that must end by `left` from now.
    pub fn actor_budget(left: Duration) -> Duration {
        left.max(READBACK_FLOOR)
    }

    /// Retry pause `attempt` (0-based) before jitter, scaled like the budgets.
    pub fn retry_pause(&self, attempt: usize) -> Option<Duration> {
        RETRY_PAUSES_S
            .get(attempt)
            .map(|seconds| Duration::from_secs(*seconds) * self.scale_permille / 1000)
    }

    /// `product` or `scaled:<permille>`: recorded in every receipt.
    pub fn label(&self) -> String {
        if self.scale_permille == 1000 {
            "product".to_owned()
        } else {
            format!("scaled:{}", self.scale_permille)
        }
    }

    /// Product timings; a `test-hooks` build may scale the round budgets
    /// from `METRILARK_TEST_LIFECYCLE_SCALE_PERMILLE` (1..=1000), never in production.
    pub fn from_environment() -> Result<Self, &'static str> {
        #[cfg(feature = "test-hooks")]
        {
            let Ok(text) = std::env::var(SCALE_ENV) else {
                return Ok(Self::PRODUCTION);
            };
            match std::env::var("METRILARK__ENV").as_deref() {
                Ok("production") | Err(_) => return Err("journal_lifecycle_test_timing_refused"),
                Ok(_) => {}
            }
            match text.parse::<u32>() {
                Ok(permille) if (1..=1000).contains(&permille) => Ok(Self::scaled(permille)),
                _ => Err("journal_lifecycle_test_timing_invalid"),
            }
        }
        #[cfg(not(feature = "test-hooks"))]
        {
            Ok(Self::PRODUCTION)
        }
    }

    /// Scaled round budgets (`test-hooks` only): dispatch, round, DETACH,
    /// short, standby, forward yield and retry pauses.
    #[cfg(feature = "test-hooks")]
    pub fn scaled(permille: u32) -> Self {
        let scale = |d: Duration| d * permille / 1000;
        let p = Self::PRODUCTION;
        Self {
            tick: p.tick,
            dispatch: scale(p.dispatch),
            round: scale(p.round),
            detach_window: scale(p.detach_window),
            short: scale(p.short),
            standby: scale(p.standby),
            forward_yield: scale(p.forward_yield),
            scale_permille: permille,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_values_are_exact() {
        let t = LifecycleTimings::PRODUCTION;
        assert_eq!(t.dispatch, Duration::from_secs(60));
        assert_eq!(t.round, Duration::from_secs(1500));
        assert_eq!(t.detach_window, Duration::from_secs(660));
        assert_eq!(t.short, Duration::from_secs(180));
        assert_eq!(t.standby, Duration::from_secs(60));
        // 2 x 11 min DETACH waits + 3 min of all other work = the 25 min round.
        assert_eq!(t.detach_window * 2 + t.short, t.round);
        assert_eq!(t.retry_pause(0), Some(Duration::from_secs(1)));
        assert_eq!(t.retry_pause(4), Some(Duration::from_secs(16)));
        assert_eq!(t.retry_pause(5), None);
        assert_eq!(t.label(), "product");
    }

    #[test]
    fn late_replay_probe_is_short_against_dispatch_and_yield() {
        let t = LifecycleTimings::PRODUCTION;
        assert_eq!(t.replay_probe(), Duration::from_secs(5));
        assert!(t.replay_probe() * 10 <= t.dispatch);
        assert!(t.replay_probe() < t.forward_yield);
    }

    #[cfg(feature = "test-hooks")]
    #[test]
    fn late_replay_probe_scales_with_the_standby_budget() {
        let t = LifecycleTimings::scaled(50);
        assert_eq!(t.standby, Duration::from_secs(3));
        assert_eq!(t.replay_probe(), Duration::from_millis(250));
        assert!(t.replay_probe() < t.dispatch);
    }

    #[cfg(not(feature = "test-hooks"))]
    #[test]
    fn release_build_ignores_the_environment() {
        assert_eq!(
            LifecycleTimings::from_environment(),
            Ok(LifecycleTimings::PRODUCTION)
        );
    }

    #[cfg(feature = "test-hooks")]
    #[test]
    fn scaling_keeps_the_budget_shape() {
        let t = LifecycleTimings::scaled(10);
        assert_eq!(t.round, Duration::from_secs(15));
        assert_eq!(t.detach_window * 2 + t.short, t.round);
        assert_eq!(t.tick, Duration::from_secs(1));
        assert_eq!(t.label(), "scaled:10");
    }
}
