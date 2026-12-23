//! Hourly size reconciliation (2-01 S6, D5; ADR-0001 §9 «Раз в час — сверка»).
//!
//! * journal: Σ `record_bytes` of closed leaves (one leaf per cycle, cached)
//!   against Σ `pg_total_relation_size` of the same leaves;
//! * keys: `225 × Σ key_usage.keys` against Σ `total_bytes` of the key leaves.
//!
//! A divergence above the threshold (default 20 %) once the larger side
//! reaches the minimum compared volume (default 1 GiB) is reported as
//! `budget_sampler_size_mismatch` (kind, permille). It never refuses
//! admission; the alert belongs to 4-08.
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditKind {
    Journal,
    Keys,
}

impl AuditKind {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Journal => "journal",
            Self::Keys => "keys",
        }
    }
}

/// Thresholds of the comparison (configuration; tests lower the volume).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditThresholds {
    pub mismatch_permille: u32,
    pub min_compare_bytes: u64,
}

/// `|logical − physical| × 1000 / physical` when the divergence is above the
/// threshold and the larger side reaches the minimum volume; else `None`.
/// A zero physical size with a logical volume reports `u32::MAX`.
pub fn mismatch(logical: u64, physical: u64, thresholds: AuditThresholds) -> Option<u32> {
    if logical.max(physical) < thresholds.min_compare_bytes {
        return None;
    }
    let difference = u128::from(logical.abs_diff(physical)) * 1_000;
    // Exact comparison; the reported value is the floor of the permille.
    if difference <= u128::from(thresholds.mismatch_permille) * u128::from(physical) {
        return None;
    }
    let permille = difference
        .checked_div(u128::from(physical))
        .unwrap_or(u128::from(u32::MAX));
    Some(u32::try_from(permille).unwrap_or(u32::MAX))
}

/// A closed journal leaf: hour bounds and its physical size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalLeaf {
    pub lower: DateTime<Utc>,
    pub upper: DateTime<Utc>,
    pub total_bytes: i64,
}

/// The per-leaf cache of Σ `record_bytes` between two hourly comparisons.
#[derive(Clone, Debug, Default)]
pub struct JournalAudit {
    leaves: Vec<JournalLeaf>,
    sums: BTreeMap<DateTime<Utc>, i64>,
}

impl JournalAudit {
    /// Starts a new round over `leaves` (closed leaves only), dropping sums.
    pub fn restart(&mut self, leaves: Vec<JournalLeaf>) {
        self.leaves = leaves;
        self.sums.clear();
    }

    /// The next leaf without a cached sum.
    pub fn next_leaf(&self) -> Option<JournalLeaf> {
        self.leaves
            .iter()
            .copied()
            .find(|leaf| !self.sums.contains_key(&leaf.lower))
    }

    pub fn record(&mut self, leaf: JournalLeaf, record_bytes: i64) {
        self.sums.insert(leaf.lower, record_bytes);
    }

    /// Drops a leaf that vanished after the round cached it, so a missing
    /// partition is not summed as zero and reported as a mismatch.
    pub fn forget(&mut self, leaf: JournalLeaf) {
        self.leaves.retain(|item| item.lower != leaf.lower);
        self.sums.remove(&leaf.lower);
    }

    /// `(logical, physical)` over the leaves summed so far; `None` before the
    /// round covered every leaf or on a negative value.
    pub fn totals(&self) -> Option<(u64, u64)> {
        if self.next_leaf().is_some() {
            return None;
        }
        self.leaves
            .iter()
            .try_fold((0_u64, 0_u64), |(logical, physical), leaf| {
                let sum = u64::try_from(*self.sums.get(&leaf.lower)?).ok()?;
                let size = u64::try_from(leaf.total_bytes).ok()?;
                Some((logical.checked_add(sum)?, physical.checked_add(size)?))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{AuditThresholds, JournalAudit, JournalLeaf, mismatch};
    use chrono::{Duration, TimeZone, Utc};

    const DEFAULT: AuditThresholds = AuditThresholds {
        mismatch_permille: 200,
        min_compare_bytes: 1 << 30,
    };

    #[test]
    fn divergence_above_twenty_percent_is_reported_in_permille() {
        let gib = 1_u64 << 30;
        assert_eq!(mismatch(gib, gib, DEFAULT), None);
        assert_eq!(
            mismatch(gib * 12 / 10, gib, DEFAULT),
            None,
            "exactly 200 ‰ is not above"
        );
        assert_eq!(mismatch(gib * 12 / 10 + 1_000_000, gib, DEFAULT), Some(200));
        assert_eq!(mismatch(gib * 2, gib, DEFAULT), Some(1_000));
        assert_eq!(
            mismatch(gib / 2, gib, DEFAULT),
            Some(500),
            "under-count too"
        );
        assert_eq!(mismatch(gib, 0, DEFAULT), Some(u32::MAX));
    }

    #[test]
    fn small_volumes_are_not_compared_unless_configured() {
        assert_eq!(mismatch(10, 1, DEFAULT), None);
        let test = AuditThresholds {
            mismatch_permille: 200,
            min_compare_bytes: 1,
        };
        assert_eq!(mismatch(10, 1, test), Some(9_000));
        assert_eq!(mismatch(0, 0, test), None);
    }

    #[test]
    fn journal_round_needs_every_leaf_before_totals() {
        let base = Utc
            .with_ymd_and_hms(2026, 11, 17, 0, 0, 0)
            .single()
            .expect("time");
        let leaf = |h: i64, size: i64| JournalLeaf {
            lower: base + Duration::hours(h),
            upper: base + Duration::hours(h + 1),
            total_bytes: size,
        };
        let mut audit = JournalAudit::default();
        assert_eq!(
            audit.totals(),
            Some((0, 0)),
            "no leaves: nothing to compare"
        );
        audit.restart(vec![leaf(0, 100), leaf(1, 300)]);
        assert_eq!(audit.next_leaf(), Some(leaf(0, 100)));
        audit.record(leaf(0, 100), 90);
        assert_eq!(audit.totals(), None);
        assert_eq!(audit.next_leaf(), Some(leaf(1, 300)));
        audit.record(leaf(1, 300), 250);
        assert_eq!(audit.next_leaf(), None);
        assert_eq!(audit.totals(), Some((340, 400)));
        audit.restart(vec![leaf(1, 300)]);
        assert_eq!(audit.totals(), None, "restart drops the cache");
    }

    #[test]
    fn a_vanished_leaf_is_skipped_instead_of_counted_as_zero() {
        let base = Utc
            .with_ymd_and_hms(2026, 11, 17, 0, 0, 0)
            .single()
            .expect("time");
        let leaf = |h: i64, size: i64| JournalLeaf {
            lower: base + Duration::hours(h),
            upper: base + Duration::hours(h + 1),
            total_bytes: size,
        };
        let mut audit = JournalAudit::default();
        audit.restart(vec![leaf(0, 100), leaf(1, 300)]);
        audit.record(leaf(0, 100), 90);
        audit.forget(leaf(1, 300));
        assert_eq!(audit.next_leaf(), None);
        assert_eq!(audit.totals(), Some((90, 100)));
    }
}
