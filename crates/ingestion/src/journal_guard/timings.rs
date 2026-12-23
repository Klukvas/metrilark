//! Product timings of the guard (ADR-0001 §3, §7, §9; model К-37).
//!
//! Only a `test-hooks` build may shorten the return streak, the return spacing
//! and the 11 min `budget_sampler` bound for the E4 tests. Entry (10 s) and the
//! reaper (20 s) are never scaled: E4 checks them in real time.
use std::time::Duration;

/// Replication lag below which the standby counts towards the return.
pub const RETURN_LAG_BYTES: i64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuardTimings {
    /// One observation, reaper pass and heartbeat per tick.
    pub tick: Duration,
    /// No synchronous streaming standby for this long → degraded.
    pub entry: Duration,
    /// Any `ingest_writer` COMMIT waiting for SyncRep this long → degraded.
    pub syncrep_entry: Duration,
    /// Standby streaming with flush lag < 16 MiB for this long → return.
    pub return_streak: Duration,
    /// Return no earlier than this after the previous entry.
    pub return_spacing: Duration,
    /// Reaper bound of SyncRep waits and of transactions holding an xid.
    pub reaper_xact: Duration,
    /// Reaper bound of any `budget_sampler` transaction.
    pub sampler_xact: Duration,
    /// Retention pass of `durability_log` (13 months, the last row stays).
    pub retention_every: Duration,
}

impl GuardTimings {
    pub const PRODUCTION: Self = Self {
        tick: Duration::from_secs(1),
        entry: Duration::from_secs(10),
        syncrep_entry: Duration::from_secs(10),
        return_streak: Duration::from_secs(60),
        return_spacing: Duration::from_secs(5 * 60),
        reaper_xact: Duration::from_secs(20),
        sampler_xact: Duration::from_secs(11 * 60),
        retention_every: Duration::from_secs(60 * 60),
    };

    /// Product timings; a `test-hooks` build may shorten the scalable three
    /// from `METRILARK_TEST_GUARD_{RETURN_STREAK,RETURN_SPACING,SAMPLER_XACT}_MS`.
    pub fn from_environment() -> Result<Self, &'static str> {
        #[cfg(feature = "test-hooks")]
        {
            scaled(Self::PRODUCTION, |name| std::env::var(name).ok())
        }
        #[cfg(not(feature = "test-hooks"))]
        {
            Ok(Self::PRODUCTION)
        }
    }
}

#[cfg(feature = "test-hooks")]
fn scaled(
    base: GuardTimings,
    read: impl Fn(&str) -> Option<String>,
) -> Result<GuardTimings, &'static str> {
    let value = |name: &str, product: Duration| -> Result<Duration, &'static str> {
        let Some(text) = read(name) else {
            return Ok(product);
        };
        match text.parse::<u64>() {
            Ok(millis) if (1..=product.as_millis()).contains(&u128::from(millis)) => {
                Ok(Duration::from_millis(millis))
            }
            _ => Err("journal_guard_test_timing_invalid"),
        }
    };
    Ok(GuardTimings {
        return_streak: value("METRILARK_TEST_GUARD_RETURN_STREAK_MS", base.return_streak)?,
        return_spacing: value(
            "METRILARK_TEST_GUARD_RETURN_SPACING_MS",
            base.return_spacing,
        )?,
        sampler_xact: value("METRILARK_TEST_GUARD_SAMPLER_XACT_MS", base.sampler_xact)?,
        ..base
    })
}

#[cfg(test)]
mod tests {
    use super::{GuardTimings, RETURN_LAG_BYTES};
    use std::time::Duration;

    #[test]
    fn production_values_are_exact() {
        let t = GuardTimings::PRODUCTION;
        assert_eq!(t.tick, Duration::from_secs(1));
        assert_eq!(t.entry, Duration::from_secs(10));
        assert_eq!(t.syncrep_entry, Duration::from_secs(10));
        assert_eq!(t.return_streak, Duration::from_secs(60));
        assert_eq!(t.return_spacing, Duration::from_secs(300));
        assert_eq!(t.reaper_xact, Duration::from_secs(20));
        assert_eq!(t.sampler_xact, Duration::from_secs(660));
        assert_eq!(t.retention_every, Duration::from_secs(3600));
        assert_eq!(RETURN_LAG_BYTES, 16_777_216);
    }

    /// Without `test-hooks` the environment can never change a timing.
    #[cfg(not(feature = "test-hooks"))]
    #[test]
    fn release_build_ignores_the_environment() {
        assert_eq!(
            GuardTimings::from_environment(),
            Ok(GuardTimings::PRODUCTION)
        );
    }

    #[cfg(feature = "test-hooks")]
    #[test]
    fn test_hooks_scale_only_return_and_sampler_bounds() {
        let read = |name: &str| Some(format!("{}", name.len() * 10));
        let t = super::scaled(GuardTimings::PRODUCTION, read).expect("scaled");
        assert_eq!(t.entry, Duration::from_secs(10), "entry is never scaled");
        assert_eq!(
            t.reaper_xact,
            Duration::from_secs(20),
            "reaper never scaled"
        );
        assert_ne!(t.return_streak, Duration::from_secs(60));
        assert_ne!(t.sampler_xact, Duration::from_secs(660));
        let invalid = super::scaled(GuardTimings::PRODUCTION, |_| Some("0".into()));
        assert_eq!(invalid, Err("journal_guard_test_timing_invalid"));
        let longer = super::scaled(GuardTimings::PRODUCTION, |_| Some("700000".into()));
        assert_eq!(longer, Err("journal_guard_test_timing_invalid"));
    }
}
