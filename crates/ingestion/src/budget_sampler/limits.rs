//! Admission limits of the budget snapshot (ADR-0001 §9, К-9; ADR-0004 п. 6).
//!
//! Rounding and comparison rule (2-01 S6, D2): every limit is an integer, the
//! floor of the exact fraction of its base (never a floor of a floor), and a
//! budget refuses when `used >= limit`. Free space refuses when `free <
//! FREE_MIN_BYTES`; age and horizon lag refuse when strictly above their bound.
use std::time::Duration;

pub const GIB: u64 = 1024 * 1024 * 1024;
pub const MIB: u64 = 1024 * 1024;

/// Unprocessed journal: 4 GiB minus the 64 MiB reserve (503 for everybody).
pub const JOURNAL_BASE_BYTES: u64 = 4 * GIB;
pub const RESERVE_BYTES: u64 = 64 * MIB;
/// Keys of the whole service: 6 GiB minus the 64 MiB reserve.
pub const KEYS_BASE_BYTES: u64 = 6 * GIB;
/// Free space of the journal volume below which everybody gets 503.
pub const FREE_MIN_BYTES: u64 = 2 * GIB;
/// Snapshot older than this (by the primary clock): 503 for everybody.
pub const SNAPSHOT_MAX_AGE: Duration = Duration::from_secs(30);
/// `written_at` further than this in the future: the snapshot is stale.
pub const SNAPSHOT_FUTURE_TOLERANCE: Duration = Duration::from_secs(1);
/// Horizon lag above this: alert flag for 2-03 (quota stop points), no refusal.
pub const HORIZON_ALERT: Duration = Duration::from_secs(60);
/// Horizon lag above this: 503 for everybody.
pub const HORIZON_STALLED_ALL: Duration = Duration::from_secs(180);
/// Bytes of one key in `organization_key_bytes` (ADR-0001 §9).
pub const KEY_ROW_BYTES: u64 = 225;

/// A share of a base as an exact fraction `numerator / denominator`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fraction {
    pub numerator: u64,
    pub denominator: u64,
}

/// Organization share of the journal: 20 % of 4 GiB.
pub const ORGANIZATION_JOURNAL_SHARE: Fraction = Fraction {
    numerator: 20,
    denominator: 100,
};
/// Side pool (lane 2): 5 % of 4 GiB.
pub const SIDE_POOL_SHARE: Fraction = Fraction {
    numerator: 5,
    denominator: 100,
};
/// Organization share of the side pool: 20 % of the pool = 1 % of 4 GiB.
pub const ORGANIZATION_SIDE_SHARE: Fraction = Fraction {
    numerator: 5 * 20,
    denominator: 100 * 100,
};
/// Side pool fill from which engagement signals are shed: half of the pool.
/// The other half stays for staging and token events, and it outlasts a stale
/// snapshot: 600 EPS (the ceiling of the service) of signals under 1 KiB for
/// 30 s are below 18 MiB, against 102 MiB of the pool and 20 MiB of one
/// organization.
pub const SIDE_POOL_SHED_SHARE: Fraction = Fraction {
    numerator: 5 * 50,
    denominator: 100 * 100,
};
/// The same half of the organization share of the side pool.
pub const ORGANIZATION_SIDE_SHED_SHARE: Fraction = Fraction {
    numerator: 5 * 20 * 50,
    denominator: 100 * 100 * 100,
};
/// Organization share of the keys: 20 % of 6 GiB (100 % → 429 in 2-02/2-03).
pub const ORGANIZATION_KEY_SHARE: Fraction = Fraction {
    numerator: 20,
    denominator: 100,
};
/// 80 % of the organization key share: the 15 EPS flag of 2-03.
pub const ORGANIZATION_KEY_FLAG: Fraction = Fraction {
    numerator: 20 * 80,
    denominator: 100 * 100,
};

/// `floor(base × numerator / denominator)` without intermediate rounding.
pub const fn floor_share(base: u64, share: Fraction) -> u64 {
    let exact = base as u128 * share.numerator as u128 / share.denominator as u128;
    // Every base and share here is far below u64::MAX; a larger exact value saturates.
    if exact > u64::MAX as u128 {
        u64::MAX
    } else {
        exact as u64
    }
}

/// Every byte limit of the snapshot, computed once by [`limits`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub journal_bytes: u64,
    pub organization_journal_bytes: u64,
    pub side_pool_bytes: u64,
    pub organization_side_bytes: u64,
    pub side_pool_shed_bytes: u64,
    pub organization_side_shed_bytes: u64,
    pub key_bytes: u64,
    pub organization_key_bytes: u64,
    pub organization_key_flag_bytes: u64,
    pub free_min_bytes: u64,
}

pub const fn limits() -> Limits {
    Limits {
        journal_bytes: JOURNAL_BASE_BYTES - RESERVE_BYTES,
        organization_journal_bytes: floor_share(JOURNAL_BASE_BYTES, ORGANIZATION_JOURNAL_SHARE),
        side_pool_bytes: floor_share(JOURNAL_BASE_BYTES, SIDE_POOL_SHARE),
        organization_side_bytes: floor_share(JOURNAL_BASE_BYTES, ORGANIZATION_SIDE_SHARE),
        side_pool_shed_bytes: floor_share(JOURNAL_BASE_BYTES, SIDE_POOL_SHED_SHARE),
        organization_side_shed_bytes: floor_share(JOURNAL_BASE_BYTES, ORGANIZATION_SIDE_SHED_SHARE),
        key_bytes: KEYS_BASE_BYTES - RESERVE_BYTES,
        organization_key_bytes: floor_share(KEYS_BASE_BYTES, ORGANIZATION_KEY_SHARE),
        organization_key_flag_bytes: floor_share(KEYS_BASE_BYTES, ORGANIZATION_KEY_FLAG),
        free_min_bytes: FREE_MIN_BYTES,
    }
}

/// The budget comparison: a budget is exhausted at `used >= limit`.
pub const fn exhausted(used: u64, limit: u64) -> bool {
    used >= limit
}

/// Free space is too low strictly below the minimum.
pub const fn volume_low(free: u64, minimum: u64) -> bool {
    free < minimum
}

#[cfg(test)]
mod tests {
    use super::{
        Fraction, GIB, MIB, ORGANIZATION_SIDE_SHARE, exhausted, floor_share, limits, volume_low,
    };

    #[test]
    fn limits_are_exact_floors_of_the_adr_fractions() {
        let l = limits();
        assert_eq!(l.journal_bytes, 4 * GIB - 64 * MIB);
        assert_eq!(l.journal_bytes, 4_227_858_432);
        // 4 GiB × 0.2 = 858 993 459.2 → floor.
        assert_eq!(l.organization_journal_bytes, 858_993_459);
        // 4 GiB × 0.05 = 214 748 364.8 → floor.
        assert_eq!(l.side_pool_bytes, 214_748_364);
        // 20 % of the pool from the exact fraction: 4 GiB × 0.01 = 42 949 672.96.
        assert_eq!(l.organization_side_bytes, 42_949_672);
        // Half of each: 107 374 182.4 and 21 474 836.48 → floor.
        assert_eq!(l.side_pool_shed_bytes, 107_374_182);
        assert_eq!(l.organization_side_shed_bytes, 21_474_836);
        assert_eq!(l.key_bytes, 6_375_342_080);
        // 6 GiB × 0.2 = 1 288 490 188.8 → floor.
        assert_eq!(l.organization_key_bytes, 1_288_490_188);
        // 6 GiB × 0.16 = 1 030 792 151.04 → floor.
        assert_eq!(l.organization_key_flag_bytes, 1_030_792_151);
        assert_eq!(l.free_min_bytes, 2 * GIB);
    }

    #[test]
    fn floor_never_rounds_up_and_uses_one_exact_fraction() {
        let third = Fraction {
            numerator: 1,
            denominator: 3,
        };
        assert_eq!(floor_share(10, third), 3);
        assert_eq!(floor_share(11, third), 3);
        assert_eq!(floor_share(12, third), 4);
        // 1 % of the base: 0 below 100 bytes, 1 from 100 on.
        assert_eq!(floor_share(99, ORGANIZATION_SIDE_SHARE), 0);
        assert_eq!(floor_share(100, ORGANIZATION_SIDE_SHARE), 1);
        assert_eq!(
            floor_share(
                u64::MAX,
                Fraction {
                    numerator: 2,
                    denominator: 1
                }
            ),
            u64::MAX
        );
    }

    /// Every budget at limit − 1 / limit / limit + 1: refused from `limit` on.
    #[test]
    fn budgets_refuse_from_the_limit_on() {
        let l = limits();
        for limit in [
            l.journal_bytes,
            l.organization_journal_bytes,
            l.side_pool_bytes,
            l.organization_side_bytes,
            l.key_bytes,
            l.organization_key_bytes,
        ] {
            assert!(!exhausted(limit - 1, limit), "{limit} − 1");
            assert!(exhausted(limit, limit), "{limit}");
            assert!(exhausted(limit + 1, limit), "{limit} + 1");
        }
    }

    #[test]
    fn free_space_refuses_strictly_below_two_gibibytes() {
        let minimum = limits().free_min_bytes;
        assert!(volume_low(minimum - 1, minimum));
        assert!(!volume_low(minimum, minimum));
        assert!(!volume_low(minimum + 1, minimum));
        assert!(volume_low(0, minimum));
    }
}
