//! Free space and published mode of the snapshot (2-01 S6, D2; ADR-0001 §9).
use std::time::Duration;

/// `guard_disk.at` older than this (primary clock) → estimate from `db_size()`.
pub const GUARD_FRESHNESS: Duration = Duration::from_secs(30);

/// Where `free_bytes` of a cycle came from (reported on change only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreeSource {
    /// Fresh `guard_disk` heartbeat (statvfs of the PGDATA volume).
    Guard,
    /// `volume_bytes − (database_bytes + wal_bytes)` of `journal.db_size()`.
    Estimate,
    /// No usable input: 0, i.e. 503 VolumeLow for everybody (fail closed).
    None,
}

impl FreeSource {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Guard => "guard",
            Self::Estimate => "estimate",
            Self::None => "none",
        }
    }
}

/// The guard heartbeat as read: free bytes and its age by `clock_timestamp()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuardDisk {
    pub free_bytes: i64,
    pub age_ms: i64,
}

impl GuardDisk {
    /// Usable only if not from the future and at most 30 s old.
    pub fn fresh_free(self) -> Option<i64> {
        let bound = i64::try_from(GUARD_FRESHNESS.as_millis()).unwrap_or(i64::MAX);
        (self.age_ms >= 0 && self.age_ms <= bound && self.free_bytes >= 0)
            .then_some(self.free_bytes)
    }
}

/// `journal.db_size()` result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DbSize {
    pub database_bytes: i64,
    pub wal_bytes: i64,
}

/// `volume − database − wal`, clamped at 0; negative inputs give 0.
pub fn estimate(volume_bytes: u64, size: DbSize) -> i64 {
    let (Ok(database), Ok(wal)) = (
        u64::try_from(size.database_bytes),
        u64::try_from(size.wal_bytes),
    ) else {
        return 0;
    };
    let free = volume_bytes.saturating_sub(database).saturating_sub(wal);
    i64::try_from(free).unwrap_or(i64::MAX)
}

/// Fresh guard value first; otherwise the estimate; otherwise 0.
pub fn free_bytes(
    guard: Option<GuardDisk>,
    volume_bytes: Option<u64>,
    db_size: Option<DbSize>,
) -> (i64, FreeSource) {
    if let Some(free) = guard.and_then(GuardDisk::fresh_free) {
        return (free, FreeSource::Guard);
    }
    match (volume_bytes, db_size) {
        (Some(volume), Some(size)) => (estimate(volume, size), FreeSource::Estimate),
        _ => (0, FreeSource::None),
    }
}

/// Published durability mode: the last `durability_log` row, empty log →
/// synchronous (S4: the barrier skip needs an explicit fresh `degraded`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Synchronous,
    Degraded,
}

impl Mode {
    pub fn from_last_row(mode: Option<&str>) -> Result<Self, &'static str> {
        match mode {
            None | Some("synchronous") => Ok(Self::Synchronous),
            Some("degraded") => Ok(Self::Degraded),
            Some(_) => Err("durability_mode_unknown"),
        }
    }

    pub const fn sql(self) -> &'static str {
        match self {
            Self::Synchronous => "synchronous",
            Self::Degraded => "degraded",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DbSize, FreeSource, GuardDisk, Mode, estimate, free_bytes};

    const SIZE: DbSize = DbSize {
        database_bytes: 600,
        wal_bytes: 300,
    };

    #[test]
    fn a_fresh_guard_wins_and_the_freshness_bound_is_inclusive() {
        for age_ms in [0, 29_999, 30_000] {
            let guard = GuardDisk {
                free_bytes: 7,
                age_ms,
            };
            assert_eq!(
                free_bytes(Some(guard), Some(1_000), Some(SIZE)),
                (7, FreeSource::Guard)
            );
        }
        for age_ms in [30_001, -1] {
            let guard = GuardDisk {
                free_bytes: 7,
                age_ms,
            };
            assert_eq!(
                free_bytes(Some(guard), Some(1_000), Some(SIZE)),
                (100, FreeSource::Estimate),
                "stale or future guard: {age_ms}"
            );
        }
    }

    #[test]
    fn without_volume_or_db_size_free_space_is_zero() {
        assert_eq!(free_bytes(None, None, Some(SIZE)), (0, FreeSource::None));
        assert_eq!(free_bytes(None, Some(1_000), None), (0, FreeSource::None));
        assert_eq!(estimate(500, SIZE), 0, "saturates at 0");
        assert_eq!(
            estimate(
                1_000,
                DbSize {
                    database_bytes: -1,
                    wal_bytes: 0
                }
            ),
            0
        );
        assert_eq!(
            estimate(
                u64::MAX,
                DbSize {
                    database_bytes: 0,
                    wal_bytes: 0
                }
            ),
            i64::MAX
        );
    }

    #[test]
    fn mode_comes_from_the_last_row_and_an_empty_log_is_synchronous() {
        assert_eq!(Mode::from_last_row(None), Ok(Mode::Synchronous));
        assert_eq!(
            Mode::from_last_row(Some("synchronous")),
            Ok(Mode::Synchronous)
        );
        assert_eq!(Mode::from_last_row(Some("degraded")), Ok(Mode::Degraded));
        assert_eq!(
            Mode::from_last_row(Some("other")),
            Err("durability_mode_unknown")
        );
        assert_eq!(Mode::Degraded.sql(), "degraded");
    }
}
