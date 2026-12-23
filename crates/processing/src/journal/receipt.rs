//! Typed in-process cycle receipt (R6/R7 producer side).

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::journal::cas::ExposureMode;
use crate::journal::read::Origin;

/// Producer receipt for one processing cycle. Reuses H / commit_processing
/// fields; no new role or helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CycleReceipt {
    pub cycle_id: Uuid,
    pub mode: ExposureMode,
    pub advanced: bool,
    pub origin: Origin,
    pub closed_h: u64,
    pub from_txid: Option<u64>,
    pub from_seq: Option<i64>,
    pub to_txid: Option<u64>,
    pub to_seq: Option<i64>,
    pub row_count: i64,
    pub min_accepted_at: Option<DateTime<Utc>>,
    pub previous_floor_p: Option<DateTime<Utc>>,
    pub processed_until: DateTime<Utc>,
    pub registry_seq: i64,
    pub bytes_by_lane: i64,
    pub checkpoint_written: bool,
    pub t_k: DateTime<Utc>,
    /// The cycle ran inside a single-row range (ADR-0006 §9): the job runs the
    /// next one at once instead of waiting a tick per record.
    pub single_row: bool,
}

impl CycleReceipt {
    pub fn is_advancing_prefix(&self) -> bool {
        self.mode == ExposureMode::Advancing && self.advanced && self.row_count > 0
    }
}
