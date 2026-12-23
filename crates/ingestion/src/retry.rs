//! `Retry-After` classes of ADR-0002 §10 (amendment 2-25) and server-side jitter.
//!
//! A 503 carries the class of its cause, never a number chosen by the writer.
//! Jitter is applied by the server, so clients cannot synchronise their retries
//! on one value. The random source is injectable to keep tests deterministic.
use std::{
    collections::hash_map::RandomState,
    fmt::Debug,
    hash::{BuildHasher, Hasher},
};

/// Retry classes. The base value is in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryClass {
    /// Lock race or LSN barrier: the winner is already durable, retry at once.
    /// Fixed 1 s, no jitter.
    Race,
    /// Overload, crash recovery, unavailable stores: 5 s ± 20 %.
    Transient,
    /// Journal, share, staging, key budget and stale budget snapshot: 15 s ± 20 %.
    Capacity,
}
impl RetryClass {
    pub const ALL: [Self; 3] = [Self::Race, Self::Transient, Self::Capacity];

    pub const fn base_seconds(self) -> u16 {
        match self {
            Self::Race => 1,
            Self::Transient => 5,
            Self::Capacity => 15,
        }
    }
    /// Inclusive range of values the server may send. Jittered classes use
    /// `[ceil(0.8 N), floor(1.2 N)]` in whole seconds (5 → 4..=6, 15 → 12..=18).
    pub const fn bounds(self) -> (u16, u16) {
        let base = self.base_seconds();
        match self {
            Self::Race => (base, base),
            Self::Transient | Self::Capacity => ((base * 4).div_ceil(5), base * 6 / 5),
        }
    }
    pub fn retry_after(self, jitter: &dyn RetryJitter) -> u16 {
        let (low, high) = self.bounds();
        let span = high - low;
        low + jitter.offset(span).min(span)
    }
}

/// Source of the jitter offset. Implementations must not be derived from
/// request data, credentials or the client address.
pub trait RetryJitter: Debug + Send + Sync {
    /// A value in `0..=span`; larger values are clamped by the caller.
    fn offset(&self, span: u16) -> u16;
}

/// Production source: a process-random SipHash key per call, no extra dependency.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemJitter;
impl RetryJitter for SystemJitter {
    fn offset(&self, span: u16) -> u16 {
        let sample = RandomState::new().build_hasher().finish();
        // The modulo bias over 2^64 is far below one part in 10^15.
        u16::try_from(sample % (u64::from(span) + 1)).unwrap_or(span)
    }
}

/// Deterministic source for tests and reproducible simulations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixedJitter {
    Lowest,
    Center,
    Highest,
}
impl RetryJitter for FixedJitter {
    fn offset(&self, span: u16) -> u16 {
        match self {
            Self::Lowest => 0,
            Self::Center => span / 2,
            Self::Highest => span,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_follow_the_adr_table_with_documented_rounding() {
        assert_eq!(RetryClass::Race.bounds(), (1, 1));
        assert_eq!(RetryClass::Transient.bounds(), (4, 6));
        assert_eq!(RetryClass::Capacity.bounds(), (12, 18));
        for class in RetryClass::ALL {
            let (low, high) = class.bounds();
            let base = f64::from(class.base_seconds());
            if class != RetryClass::Race {
                assert_eq!(f64::from(low), (base * 0.8).ceil());
                assert_eq!(f64::from(high), (base * 1.2).floor());
            }
        }
    }
    #[test]
    fn fixed_sources_give_exact_values_per_class() {
        for (class, lowest, center, highest) in [
            (RetryClass::Race, 1, 1, 1),
            (RetryClass::Transient, 4, 5, 6),
            (RetryClass::Capacity, 12, 15, 18),
        ] {
            assert_eq!(class.retry_after(&FixedJitter::Lowest), lowest);
            assert_eq!(class.retry_after(&FixedJitter::Center), center);
            assert_eq!(class.retry_after(&FixedJitter::Highest), highest);
        }
    }
    #[test]
    fn race_class_has_no_jitter_even_from_a_hostile_source() {
        #[derive(Debug)]
        struct Maximum;
        impl RetryJitter for Maximum {
            fn offset(&self, _: u16) -> u16 {
                u16::MAX
            }
        }
        assert_eq!(RetryClass::Race.retry_after(&Maximum), 1);
        assert_eq!(RetryClass::Transient.retry_after(&Maximum), 6);
        assert_eq!(RetryClass::Capacity.retry_after(&Maximum), 18);
    }
    #[test]
    fn system_source_stays_in_range_and_actually_varies() {
        for class in RetryClass::ALL {
            let (low, high) = class.bounds();
            let seen: std::collections::BTreeSet<_> =
                (0..400).map(|_| class.retry_after(&SystemJitter)).collect();
            assert!(seen.iter().all(|value| (low..=high).contains(value)));
            // 400 draws over at most 7 values: missing one has probability < 1e-30.
            assert_eq!(seen.len(), usize::from(high - low) + 1, "{class:?}");
        }
    }
}
