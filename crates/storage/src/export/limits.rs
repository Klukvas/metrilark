//! The organization limits of `createExport` (decision 0-31, finding N3-16)
//! and the service storage budget (decision D-4, finding B2-16). Both are
//! read under `FOR UPDATE` of the organization row, so two concurrent
//! requests never both pass.
use crate::auth::transaction::Tx;
use crate::projects::ProjectError;
use chrono::{DateTime, Duration, Utc};
use uuid::Uuid;

/// Jobs of one organization in `queued` and `running` at once.
pub const MAX_CONCURRENT: usize = 2;
/// Jobs one organization creates in a rolling 24 hours.
pub const MAX_PER_WINDOW: usize = 20;
/// `Retry-After` of the third concurrent job: when a slot frees is unknown.
pub const CONCURRENT_RETRY_SECS: u64 = 60;
/// Sum of `size_bytes` of stored objects above which nothing new starts.
pub const STORAGE_BUDGET_BYTES: i64 = 20_000_000_000;
/// `Retry-After` of the budget refusal: files expire on a 7-day clock.
pub const STORAGE_RETRY_SECS: u64 = 3600;
const WINDOW_HOURS: i64 = 24;

/// An organization's job as the limits see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WindowRow {
    pub running: bool,
    pub created_at: DateTime<Utc>,
}

/// Seconds to wait before one more job fits, or None when it fits now.
/// Running jobs answer first: their end is unknown, so a fixed minute.
pub(super) fn retry_after(rows: &[WindowRow], now: DateTime<Utc>) -> Option<u64> {
    if rows.iter().filter(|row| row.running).count() >= MAX_CONCURRENT {
        return Some(CONCURRENT_RETRY_SECS);
    }
    let window_start = now - Duration::hours(WINDOW_HOURS);
    let mut created: Vec<DateTime<Utc>> = rows
        .iter()
        .map(|row| row.created_at)
        .filter(|at| *at > window_start)
        .collect();
    if created.len() < MAX_PER_WINDOW {
        return None;
    }
    created.sort_unstable();
    // The row whose exit leaves room for one more.
    let frees = created[created.len() - MAX_PER_WINDOW] + Duration::hours(WINDOW_HOURS);
    let millis = (frees - now).num_milliseconds().max(1);
    Some(u64::try_from(millis).map_or(1, |ms| ms.div_ceil(1000)))
}

/// The organization's jobs that count: still going, or created in the window.
pub(super) async fn window(
    tx: &mut Tx<'_>,
    organization: Uuid,
) -> Result<Vec<WindowRow>, ProjectError> {
    let rows=sqlx::query!("/*cp:export_org_window*/ SELECT state,created_at FROM public.export WHERE organization_id=$1 AND (state IN ('queued','running') OR created_at>now()-interval '24 hours')",organization).fetch_all(&mut **tx).await.map_err(ProjectError::db)?;
    Ok(rows
        .into_iter()
        .map(|row| WindowRow {
            running: matches!(row.state.as_str(), "queued" | "running"),
            created_at: row.created_at,
        })
        .collect())
}

/// Whether the objects still stored are over the budget. A row keeps its
/// `object_key` until the nightly job deletes the object (D-6).
pub(super) async fn over_budget(tx: &mut Tx<'_>) -> Result<bool, ProjectError> {
    let rows=sqlx::query!("/*cp:export_stored_sizes*/ SELECT size_bytes FROM public.export WHERE object_key IS NOT NULL AND size_bytes IS NOT NULL").fetch_all(&mut **tx).await.map_err(ProjectError::db)?;
    let stored = rows
        .into_iter()
        .filter_map(|row| row.size_bytes)
        .fold(0_i64, i64::saturating_add);
    Ok(stored > STORAGE_BUDGET_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 16, 12, 0, 0).unwrap()
    }

    fn row(running: bool, minutes_ago: i64) -> WindowRow {
        WindowRow {
            running,
            created_at: now() - Duration::minutes(minutes_ago),
        }
    }

    #[test]
    fn two_running_answer_a_minute_before_the_window() {
        let rows: Vec<_> = (0..20)
            .map(|i| row(false, i))
            .chain([row(true, 1), row(true, 2)])
            .collect();
        assert_eq!(retry_after(&rows, now()), Some(CONCURRENT_RETRY_SECS));
        assert_eq!(retry_after(&rows[..21], now()), Some(24 * 3600 - 18 * 60));
    }

    #[test]
    fn the_window_frees_with_its_oldest_row() {
        let mut rows: Vec<_> = (0..19).map(|i| row(false, 10 + i)).collect();
        assert_eq!(retry_after(&rows, now()), None);
        rows.push(row(false, 23 * 60 + 59));
        assert_eq!(retry_after(&rows, now()), Some(60));
        // A row past 24 hours no longer counts.
        rows.push(row(false, 24 * 60 + 1));
        assert_eq!(retry_after(&rows, now()), Some(60));
        let partial = WindowRow {
            running: false,
            created_at: now() - Duration::hours(24) + Duration::milliseconds(1500),
        };
        rows[19] = partial;
        assert_eq!(retry_after(&rows, now()), Some(2), "seconds round up");
    }

    #[test]
    fn finished_jobs_leave_the_concurrent_slots() {
        let rows = [row(false, 1), row(false, 2), row(true, 3)];
        assert_eq!(retry_after(&rows, now()), None);
    }
}
