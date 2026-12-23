//! The monthly lock extension of the archive (ADR-0008 п. 7: 400 days, then
//! extended up to the ledger's own term). Objects whose COMPLIANCE retention
//! ends within `extend_below_days` get `lock_days` from now; the shortest
//! remaining lock afterwards is `ledger_archive_min_lock_seconds`.
//! Extension on a real Object Lock is NOT_TESTED until 6-01.

use super::{ArchiveStore, LockPolicy, StoreError};
use chrono::{DateTime, Duration, Utc};

/// What one extension run found and did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockReport {
    pub objects: usize,
    pub extended: usize,
    /// `None` when the archive holds no object yet.
    pub min_lock_seconds: Option<i64>,
}

/// Extends the short locks and reports the shortest one left. With the
/// substitute policy nothing is read or written and the report carries the
/// configured value.
pub async fn extend_locks(
    store: &dyn ArchiveStore,
    policy: LockPolicy,
    now: DateTime<Utc>,
) -> Result<LockReport, StoreError> {
    let keys = store.list().await?;
    let (extend_below_days, target) = match policy {
        LockPolicy::Substitute { lock_seconds } => {
            return Ok(LockReport {
                objects: keys.len(),
                extended: 0,
                min_lock_seconds: Some(i64::try_from(lock_seconds).unwrap_or(i64::MAX)),
            });
        }
        LockPolicy::Compliance {
            extend_below_days, ..
        } => (
            Duration::days(i64::from(extend_below_days)),
            policy.retain_until(now).ok_or(StoreError::Rejected)?,
        ),
    };
    let mut report = LockReport {
        objects: keys.len(),
        extended: 0,
        min_lock_seconds: None,
    };
    for key in &keys {
        // An object without retention counts as expiring now.
        let current = store.retain_until(key).await?.unwrap_or(now);
        let until = if current - now < extend_below_days {
            store.extend(key, target).await?;
            report.extended += 1;
            target
        } else {
            current
        };
        let left = (until - now).num_seconds();
        report.min_lock_seconds = Some(report.min_lock_seconds.map_or(left, |min| min.min(left)));
    }
    Ok(report)
}
