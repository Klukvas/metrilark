//! Window counters of the usage screen (metering.md «Экран потребления»).
//!
//! The mirror stores signed counters: after a seed a project row may be
//! negative, and nothing orders its fields (owner decision 2026-11-30, 2-03).
//! Admission, the stop point and the letters compare the signed sums; the
//! screen shows `max(0, x)` of every field of every project row, and its
//! organization total is the sum of those clamped rows (council 3-15 / S3-03).

/// One `quota_state_project` row's counters as stored, sign included.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MirrorCounts {
    pub prod_accepted: i64,
    pub prod_billable: i64,
    pub trusted_billable: i64,
    pub bot: i64,
    pub staging: i64,
    pub diagnostic: i64,
}

/// OpenAPI `UsageCounts`: every field is at least zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageCounts {
    pub accepted: i64,
    pub billable: i64,
    pub trusted_billable: i64,
    pub bot: i64,
    pub staging: i64,
    pub diagnostic: i64,
}

impl MirrorCounts {
    /// `max(0, x)` per field; relations between the fields may not survive.
    pub fn clamped(self) -> UsageCounts {
        UsageCounts {
            accepted: self.prod_accepted.max(0),
            billable: self.prod_billable.max(0),
            trusted_billable: self.trusted_billable.max(0),
            bot: self.bot.max(0),
            staging: self.staging.max(0),
            diagnostic: self.diagnostic.max(0),
        }
    }
}

impl UsageCounts {
    /// Field-wise sum. Clamped counters only grow, so the sum saturates at
    /// `i64::MAX` instead of wrapping into a negative number.
    pub fn plus(self, other: Self) -> Self {
        Self {
            accepted: self.accepted.saturating_add(other.accepted),
            billable: self.billable.saturating_add(other.billable),
            trusted_billable: self.trusted_billable.saturating_add(other.trusted_billable),
            bot: self.bot.saturating_add(other.bot),
            staging: self.staging.saturating_add(other.staging),
            diagnostic: self.diagnostic.saturating_add(other.diagnostic),
        }
    }

    /// The organization total the screen shows: the sum of clamped rows.
    pub fn total_of(rows: impl IntoIterator<Item = Self>) -> Self {
        rows.into_iter().fold(Self::default(), Self::plus)
    }
}

/// Signed organization sums before any clamp, in wide arithmetic: what
/// admission, the stop point and the letters compare.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SignedTotals {
    pub accepted: i128,
    pub billable: i128,
    pub trusted_billable: i128,
}

impl SignedTotals {
    pub fn of(rows: impl IntoIterator<Item = MirrorCounts>) -> Self {
        rows.into_iter().fold(Self::default(), |sum, row| Self {
            accepted: sum.accepted + i128::from(row.prod_accepted),
            billable: sum.billable + i128::from(row.prod_billable),
            trusted_billable: sum.trusted_billable + i128::from(row.trusted_billable),
        })
    }

    /// `trusted_billable ⊆ billable ⊆ accepted` on the signed sums.
    pub fn nested(self) -> bool {
        self.trusted_billable <= self.billable && self.billable <= self.accepted
    }
}
