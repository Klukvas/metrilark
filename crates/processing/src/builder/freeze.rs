//! `frozen_day_digest` write on day freeze (data-model / ADR-0006 §6).

use chrono::{DateTime, NaiveDate, Utc};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Totals copied from `agg_day` at freeze time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayTotals {
    pub visitors: i64,
    pub visits: i64,
    pub pageviews: i64,
    pub events: i64,
}

/// One digest row ready for INSERT/UPDATE under `cp_collector`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenDayDigest {
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub analytic_date: NaiveDate,
    pub metrics_v: u16,
    pub totals: DayTotals,
    pub dim_hash: [u8; 32],
    pub frozen_at: DateTime<Utc>,
}

/// Hash of ordered `agg_dim_daily` value rows for the day (opaque 32 bytes).
pub fn dim_hash_from_rows(rows: impl IntoIterator<Item = (String, String, u64)>) -> [u8; 32] {
    let mut ordered: Vec<_> = rows.into_iter().collect();
    ordered.sort();
    let mut hasher = Sha256::new();
    for (dimension, value, count) in ordered {
        hasher.update(dimension.as_bytes());
        hasher.update([0]);
        hasher.update(value.as_bytes());
        hasher.update([0]);
        hasher.update(count.to_le_bytes());
        hasher.update([0xff]);
    }
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Build the digest row the builder writes when a day becomes frozen.
pub fn freeze_digest(
    project_id: Uuid,
    environment_id: Uuid,
    analytic_date: NaiveDate,
    metrics_v: u16,
    totals: DayTotals,
    dim_hash: [u8; 32],
    frozen_at: DateTime<Utc>,
) -> FrozenDayDigest {
    FrozenDayDigest {
        project_id,
        environment_id,
        analytic_date,
        metrics_v,
        totals,
        dim_hash,
        frozen_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dim_hash_is_order_independent_input_after_sort() {
        let a = dim_hash_from_rows([
            ("path".into(), "/a".into(), 3),
            ("path".into(), "/b".into(), 1),
        ]);
        let b = dim_hash_from_rows([
            ("path".into(), "/b".into(), 1),
            ("path".into(), "/a".into(), 3),
        ]);
        assert_eq!(a, b);
        assert_ne!(a, [0u8; 32]);
    }

    #[test]
    fn freeze_digest_preserves_totals() {
        let dig = freeze_digest(
            Uuid::from_u128(1),
            Uuid::from_u128(2),
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            1,
            DayTotals {
                visitors: 10,
                visits: 12,
                pageviews: 40,
                events: 5,
            },
            [7u8; 32],
            Utc::now(),
        );
        assert_eq!(dig.totals.pageviews, 40);
        assert_eq!(dig.dim_hash, [7u8; 32]);
    }
}
