//! Product cleanup ceilings (ADR-0001 §9). The release binary passes only these.
//! `test-hooks` may shorten them; it cannot raise them.
use std::time::Duration;

/// How long a closed hour is kept, and how many processed bytes force an
/// earlier drop of the oldest hour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanupLimits {
    retention: Duration,
    accounted_bytes: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitsError {
    /// Zero, or a retention / byte cap above the product ceiling.
    AboveCeiling,
}

impl CleanupLimits {
    /// 72 hours.
    pub const RETENTION: Duration = Duration::from_secs(72 * 60 * 60);
    /// 8 GiB.
    pub const ACCOUNTED_BYTES: i64 = 8 * 1024 * 1024 * 1024;

    pub const PRODUCTION: Self = Self {
        retention: Self::RETENTION,
        accounted_bytes: Self::ACCOUNTED_BYTES,
    };

    pub const fn retention_seconds(self) -> i64 {
        self.retention.as_secs() as i64
    }

    pub const fn accounted_bytes(self) -> i64 {
        self.accounted_bytes
    }

    /// Shorter retention and a smaller byte cap for E7. Values above the
    /// product ceilings are rejected, so a test build cannot keep hours longer
    /// than production or wait for more than 8 GiB.
    #[cfg(feature = "test-hooks")]
    pub fn with_test_overrides(
        retention: Duration,
        accounted_bytes: i64,
    ) -> Result<Self, LimitsError> {
        if retention.is_zero()
            || retention > Self::RETENTION
            || !(1..=Self::ACCOUNTED_BYTES).contains(&accounted_bytes)
        {
            return Err(LimitsError::AboveCeiling);
        }
        Ok(Self {
            retention,
            accounted_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::CleanupLimits;

    #[test]
    fn product_ceilings_are_72h_and_8gib() {
        let limits = CleanupLimits::PRODUCTION;
        assert_eq!(limits.retention_seconds(), 72 * 60 * 60);
        assert_eq!(limits.accounted_bytes(), 8 * 1024 * 1024 * 1024);
        assert_eq!(
            limits.retention_seconds(),
            i64::try_from(CleanupLimits::RETENTION.as_secs()).expect("seconds")
        );
    }

    #[cfg(feature = "test-hooks")]
    #[test]
    fn overrides_cannot_exceed_the_product_ceiling() {
        use super::LimitsError;
        use std::time::Duration;
        assert_eq!(
            CleanupLimits::with_test_overrides(Duration::ZERO, 1),
            Err(LimitsError::AboveCeiling)
        );
        assert_eq!(
            CleanupLimits::with_test_overrides(
                CleanupLimits::RETENTION + Duration::from_secs(1),
                1
            ),
            Err(LimitsError::AboveCeiling)
        );
        assert_eq!(
            CleanupLimits::with_test_overrides(
                CleanupLimits::RETENTION,
                CleanupLimits::ACCOUNTED_BYTES + 1
            ),
            Err(LimitsError::AboveCeiling)
        );
        let shortened = CleanupLimits::with_test_overrides(Duration::from_secs(3600), 1)
            .expect("within the ceiling");
        assert_eq!(shortened.retention_seconds(), 3600);
        assert_eq!(shortened.accounted_bytes(), 1);
    }
}
