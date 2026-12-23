//! Observation of the zero tombstones a DROP leaves on the primary: they are
//! only watched (never a CHECKPOINT request) and become a 4-08 signal when
//! older than 2 x checkpoint_timeout.
use super::events::LifecycleEvent;
use super::round::micros;
use super::runner::{Lifecycle, LifecycleError};
use super::schedule;
use super::sql;
use super::witness;
use crate::journal_readback::{ActorPhase, Manifest};
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// Observation of the zero tombstones of a dropped pair (never a request).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TombstoneState {
    /// Main segment 0 paths still present on the primary (SQL witness).
    pub present: usize,
    pub dropped_at: DateTime<Utc>,
    /// Completed checkpoints so far (`pg_stat_checkpointer.num_done`).
    pub checkpoints_done: i64,
    pub checkpoint_timeout_s: i64,
    pub overdue: bool,
}

impl Lifecycle {
    /// Checkpoints are only observed (ADR-0001 §5): the zero tombstones of a
    /// dropped pair disappear at a natural checkpoint; older than
    /// 2 x checkpoint_timeout they are a 4-08 signal (`journal_readback_tombstone_overdue`).
    pub async fn observe_tombstones(
        &mut self,
        operation_id: Uuid,
    ) -> Result<TombstoneState, LifecycleError> {
        let rows = sql::export(&self.pools.primary, operation_id, "status")
            .await
            .map_err(LifecycleError::sql("export_status"))?;
        let manifest = rows
            .iter()
            .find(|row| row.row_kind == "manifest")
            .and_then(|row| row.header.as_deref())
            .ok_or(LifecycleError::Export("manifest"))?;
        let manifest =
            Manifest::from_header(manifest).map_err(|_| LifecycleError::Export("manifest"))?;
        let dropped_at = manifest
            .phases
            .iter()
            .find(|record| record.phase == "drop_committed")
            .map(|record| micros(record.at_us))
            .ok_or(LifecycleError::Export("drop_committed"))?;
        let saved = self
            .saved_items(operation_id, ActorPhase::Tombstone)
            .await?;
        let witness = sql::sql_witness(&self.pools.primary, operation_id)
            .await
            .map_err(LifecycleError::sql("sql_witness"))?;
        let present =
            witness::present_tombstones(&saved, &witness).map_err(LifecycleError::Export)?;
        let (checkpoints_done, checkpoint_timeout_s) = sql::checkpoints(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("checkpoints"))?;
        let now = sql::clock(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("clock"))?;
        let overdue = schedule::tombstone_overdue(present, dropped_at, now, checkpoint_timeout_s);
        if overdue {
            self.emit(LifecycleEvent::TombstoneOverdue { operation_id });
        }
        Ok(TombstoneState {
            present,
            dropped_at,
            checkpoints_done,
            checkpoint_timeout_s,
            overdue,
        })
    }
}
