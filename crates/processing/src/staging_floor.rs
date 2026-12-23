//! The daily move of the staging raw floor into `staging_raw_floor` under
//! `maint` (4-07 S20; ADR-0006, «Дополнение 3-10 S10c», finding B2-8).
//! `system.part_log` keeps 30 days: a staging environment quiet for longer
//! would lose its TTL drops from the log, and its reports would answer zeros
//! for dropped days again. Once a day in the maintenance window (ADR-0007
//! п. 13, 01:00–03:00 UTC) `maint` appends the newest drop it sees with the
//! drop's own time; rows are only appended and reports take maxima, so a
//! repeated or concurrent move is harmless.
//!
//! The worker's deletion cycle polls it every minute with the runner's
//! `maint` client (4-06 S21).
use crate::deletion::ch::{MaintClient, MaintError};
use chrono::{DateTime, NaiveDate, Timelike, Utc};
use metrilark_storage::report_ch_error::ReportReadError;
use metrilark_storage::staging_floor::{FloorSeen, newest_ttl_drop};
use std::sync::Arc;
use tokio::sync::Mutex;

const KEEP: &str = include_str!("staging_floor_keep.ch.sql");
/// The maintenance window, UTC hours `[start, end)`.
const WINDOW: std::ops::Range<u32> = 1..3;

/// Stable codes only.
#[derive(Debug, thiserror::Error)]
pub enum StagingFloorError {
    #[error("{}", .0.code())]
    Maint(#[from] MaintError),
    #[error("staging_floor_read")]
    Read(ReportReadError),
    #[error("staging_floor_keep")]
    Keep(#[source] clickhouse::error::Error),
}

impl StagingFloorError {
    pub fn code(&self) -> &'static str {
        match self {
            StagingFloorError::Maint(error) => error.code(),
            StagingFloorError::Read(_) => "staging_floor_read",
            StagingFloorError::Keep(_) => "staging_floor_keep",
        }
    }
}

/// Moves the newest TTL drop into `staging_raw_floor`; `None` when staging
/// never had a day dropped (or `part_log` has forgotten it, and the table
/// already holds it).
pub async fn keep_staging_floor(
    client: &MaintClient,
) -> Result<Option<FloorSeen>, StagingFloorError> {
    client.ensure_maint().await?;
    let Some(seen) = newest_ttl_drop(client.ch())
        .await
        .map_err(StagingFloorError::Read)?
    else {
        return Ok(None);
    };
    let observed_at = u32::try_from(seen.observed_at.timestamp())
        .map_err(|_| StagingFloorError::Maint(MaintError::ClockInvalid))?;
    client
        .ch()
        .query(KEEP)
        .param("floor", seen.floor)
        .param("observed_at", observed_at)
        .execute()
        .await
        .map_err(StagingFloorError::Keep)?;
    Ok(Some(seen))
}

/// Pollable once-a-night move: the worker may poll every minute.
#[derive(Clone)]
pub struct NightlyStagingFloor {
    client: MaintClient,
    last_run: Arc<Mutex<Option<NaiveDate>>>,
}

impl std::fmt::Debug for NightlyStagingFloor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NightlyStagingFloor")
            .finish_non_exhaustive()
    }
}

impl NightlyStagingFloor {
    pub fn new(client: MaintClient) -> Self {
        Self {
            client,
            last_run: Arc::new(Mutex::new(None)),
        }
    }

    /// Runs the move once per UTC night inside the window; a failure leaves
    /// the night unmarked so the next poll retries.
    pub async fn run_due(
        &self,
        wall: DateTime<Utc>,
    ) -> Result<Option<FloorSeen>, StagingFloorError> {
        let mut last_run = self.last_run.lock().await;
        if !is_due(wall, *last_run) {
            return Ok(None);
        }
        let kept = keep_staging_floor(&self.client).await?;
        *last_run = Some(wall.date_naive());
        Ok(kept)
    }
}

fn is_due(wall: DateTime<Utc>, last: Option<NaiveDate>) -> bool {
    WINDOW.contains(&wall.hour()) && last != Some(wall.date_naive())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_move_runs_once_a_night_inside_the_maintenance_window() {
        let date = NaiveDate::from_ymd_opt(2027, 3, 20).expect("date");
        let at = |h, m| date.and_hms_opt(h, m, 0).expect("time").and_utc();
        assert!(!is_due(at(0, 59), None));
        assert!(is_due(at(1, 0), None));
        assert!(is_due(at(2, 59), None));
        assert!(!is_due(at(3, 0), None));
        assert!(!is_due(at(1, 30), Some(date)));
        assert!(is_due(at(1, 30), date.pred_opt()));
    }

    #[test]
    fn the_keep_statement_appends_only_from_parameters() {
        assert!(KEEP.starts_with("INSERT INTO staging_raw_floor (floor_date, observed_at)"));
        assert!(KEEP.contains("{floor:Date}"));
        assert!(KEEP.contains("{observed_at:UInt32}"));
        assert!(!KEEP.contains("unknown_since"));
        assert!(!KEEP.contains('\''));
    }
}
