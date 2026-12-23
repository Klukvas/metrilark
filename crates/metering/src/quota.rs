//! Window quota arithmetic. Counts retain their sign until the comparison.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuotaLimits {
    pub included_events: i64,
    pub stop_point_pct: i32,
    pub trusted_stop_pct: Option<i32>,
    pub tolerance: i64,
    pub staging_limit: i64,
    pub window_credit: i64,
    pub trial: bool,
}

impl QuotaLimits {
    pub fn valid(self) -> bool {
        self.included_events > 0
            && self.stop_point_pct > 0
            && self.trusted_stop_pct.is_none_or(|pct| pct > 0)
            && self.tolerance >= 0
            && i128::from(self.staging_limit) == staging_limit(self.included_events, self.trial)
            && self.window_credit >= 0
    }

    /// Credits extend production admission, independently of tariff versions.
    /// Staging has its own limit without production credits or grace.
    pub fn stop_point(self, trusted: bool, staging: bool) -> i128 {
        if staging {
            return staging_limit(self.included_events, self.trial);
        }
        let pct = if self.trial {
            100
        } else if trusted {
            self.trusted_stop_pct.unwrap_or(self.stop_point_pct)
        } else {
            self.stop_point_pct
        };
        crate::notice::notice_point(self.included_events, pct, self.window_credit)
    }
}

/// Default staging volume specified by ADR-0004 §7.
pub fn staging_limit(included_events: i64, trial: bool) -> i128 {
    if trial {
        10_000
    } else {
        (i128::from(included_events) / 10).max(10_000)
    }
}

/// Compare the count before a request, allowing a boundary batch in full.
pub fn quota_stopped(count: i128, stop_point: i128) -> bool {
    count >= stop_point
}

/// Strict thresholds: exactly 60 seconds or 20,000 remaining stays open.
pub fn horizon_quota_stalled(lag_ms: u64, count: i128, stop_point: i128) -> bool {
    lag_ms > 60_000 && stop_point - count < 20_000
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paid() -> QuotaLimits {
        QuotaLimits {
            included_events: 100_000,
            stop_point_pct: 120,
            trusted_stop_pct: Some(150),
            tolerance: 20_000,
            staging_limit: 10_000,
            window_credit: 73,
            trial: false,
        }
    }

    #[test]
    fn points_use_their_own_percent_and_credit_but_not_tolerance() {
        assert_eq!(paid().stop_point(false, false), 120_073);
        assert_eq!(paid().stop_point(true, false), 150_073);
        assert_eq!(paid().stop_point(true, true), 10_000);
        assert_eq!(
            QuotaLimits {
                trusted_stop_pct: None,
                ..paid()
            }
            .stop_point(true, false),
            120_073
        );
        assert_eq!(
            QuotaLimits {
                trial: true,
                ..paid()
            }
            .stop_point(true, false),
            100_073
        );
    }

    #[test]
    fn staging_is_ten_percent_with_floor_and_fixed_trial_limit() {
        assert_eq!(staging_limit(50_000, false), 10_000);
        assert_eq!(staging_limit(1_000_000, false), 100_000);
        assert_eq!(staging_limit(1_000_000, true), 10_000);
    }

    #[test]
    fn signed_counts_and_boundary_batches_are_not_floored_or_reserved() {
        assert!(!quota_stopped(-100, 1));
        assert!(!quota_stopped(119_999, 120_000));
        assert!(quota_stopped(120_000, 120_000));
        assert!(quota_stopped(120_100, 120_000));
    }

    #[test]
    fn horizon_thresholds_are_strict() {
        assert!(!horizon_quota_stalled(60_000, 110_000, 120_000));
        assert!(!horizon_quota_stalled(60_001, 100_000, 120_000));
        assert!(horizon_quota_stalled(60_001, 100_001, 120_000));
    }

    #[test]
    fn wide_arithmetic_preserves_extreme_points() {
        let limits = QuotaLimits {
            included_events: i64::MAX,
            window_credit: i64::MAX,
            ..paid()
        };
        assert!(limits.stop_point(true, false) > i128::from(i64::MAX));
        assert!(!quota_stopped(
            i128::from(i64::MAX),
            limits.stop_point(true, false)
        ));
    }
}
