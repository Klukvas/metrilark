//! Worker startup checks: `mapping_v` and unclean ClickHouse (ADR-0006 §2, §10).

use crate::checkpoint::{CheckpointRow, IngestCheckpoint, PositionKind};
use crate::mapping::CURRENT_MAPPING_V;
use chrono::{DateTime, Duration, Utc};
use clickhouse::Client;
use thiserror::Error;
use uuid::Uuid;

/// Overlap window matching restore step 4 / FREEZE (ADR-0006 §10).
pub const CHECKPOINT_OVERLAP: Duration = Duration::minutes(10);
/// The newest checkpoint written [`CHECKPOINT_OVERLAP`] before the newest one.
/// The overlap is bound from [`CHECKPOINT_OVERLAP`], never written in SQL.
const OVERLAP_CHECKPOINT: &str = include_str!("overlap_checkpoint.ch.sql");
const MAX_MAPPING_V: &str = include_str!("max_mapping_v.ch.sql");
const BROKEN_PARTS: &str = include_str!("broken_parts.ch.sql");

#[derive(Debug, Error)]
pub enum StartupError {
    #[error("clickhouse: {0}")]
    ClickHouse(#[from] clickhouse::error::Error),
    #[error("data mapping_v {data} is newer than worker {worker}; refusing start")]
    MappingTooNew { data: u16, worker: u16 },
    #[error("unclean clickhouse start; rollback to checkpoint required")]
    Unclean { plan: Box<UncleanRollbackPlan> },
    #[error("checkpoint decode: {0}")]
    Checkpoint(String),
}

/// Target journal cursor derived from the CH overlap checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncleanRollbackPlan {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub stream: String,
    pub journal_epoch: u32,
    pub position_kind: PositionKind,
    pub journal_txid: Option<u64>,
    pub journal_seq: Option<i64>,
    pub accepted_at: Option<DateTime<Utc>>,
    pub processed_until: DateTime<Utc>,
    pub written_at: DateTime<Utc>,
}

/// `max(mapping_v)` across raw ∪ staging ∪ quarantine.
pub async fn max_mapping_v(client: &Client) -> Result<u16, StartupError> {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        v: u16,
    }
    let row = client.query(MAX_MAPPING_V).fetch_one::<Row>().await?;
    Ok(row.v)
}

/// Refuse start when ClickHouse already holds a newer mapping version.
pub async fn require_mapping_compatible(client: &Client) -> Result<u16, StartupError> {
    let data = max_mapping_v(client).await?;
    if data > CURRENT_MAPPING_V {
        return Err(StartupError::MappingTooNew {
            data,
            worker: CURRENT_MAPPING_V,
        });
    }
    Ok(data)
}

/// True when `system.detached_parts` lists a `broken*` part for analytics tables.
pub async fn clickhouse_is_unclean(client: &Client) -> Result<bool, StartupError> {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        n: u64,
    }
    let row = client
        .query(BROKEN_PARTS)
        .param(
            "tables",
            vec![
                "events_raw".to_string(),
                "events_raw_staging".to_string(),
                "quarantine".to_string(),
                "dirty_days".to_string(),
                "ingest_checkpoint".to_string(),
            ],
        )
        .param("broken", "broken")
        .fetch_one::<Row>()
        .await?;
    Ok(row.n > 0)
}

/// Select the CH checkpoint with `written_at ≤ max(written_at) − CHECKPOINT_OVERLAP`
/// (restore step 4).
pub async fn fetch_overlap_checkpoint(
    client: &Client,
    stream: &str,
) -> Result<Option<UncleanRollbackPlan>, StartupError> {
    // `CheckpointRow` reads the `position_kind` enum and the DateTime64
    // columns as the writer wrote them (3-07 S5: `reinterpretAsUInt8` of an
    // Enum8 is an error in ClickHouse, so no plan was ever produced).
    let row = client
        .query(OVERLAP_CHECKPOINT)
        .param("stream", stream)
        .param("overlap_seconds", CHECKPOINT_OVERLAP.num_seconds())
        .fetch_optional::<CheckpointRow>()
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(UncleanRollbackPlan {
        dataset_id: row.dataset_id,
        activation_id: row.activation_id,
        stream: row.stream,
        journal_epoch: row.journal_epoch,
        position_kind: row.position_kind,
        journal_txid: row.journal_txid,
        journal_seq: row.journal_seq,
        accepted_at: row.accepted_at,
        processed_until: row.processed_until,
        written_at: row.written_at,
    }))
}

/// Build the typed checkpoint the unclean path would restore toward.
pub fn plan_to_checkpoint(plan: &UncleanRollbackPlan) -> Result<IngestCheckpoint, StartupError> {
    use crate::checkpoint::CheckpointOrigin;
    let origin = CheckpointOrigin {
        dataset_id: plan.dataset_id,
        activation_id: plan.activation_id,
    };
    match plan.position_kind {
        PositionKind::BootstrapBottom => IngestCheckpoint::bootstrap_bottom(
            origin,
            plan.stream.clone(),
            plan.journal_epoch,
            plan.processed_until,
            plan.written_at,
        ),
        PositionKind::RestoredMissing => {
            let (txid, seq) = match (plan.journal_txid, plan.journal_seq) {
                (Some(t), Some(s)) => (t, s),
                _ => {
                    return Err(StartupError::Checkpoint(
                        "restored_missing needs txid/seq".into(),
                    ));
                }
            };
            IngestCheckpoint::restored_missing(
                origin,
                plan.stream.clone(),
                plan.journal_epoch,
                (txid, seq),
                (plan.processed_until, plan.written_at),
            )
        }
        PositionKind::Known => {
            let (txid, seq, at) = match (plan.journal_txid, plan.journal_seq, plan.accepted_at) {
                (Some(t), Some(s), Some(a)) => (t, s, a),
                _ => {
                    return Err(StartupError::Checkpoint(
                        "known needs txid/seq/accepted_at".into(),
                    ));
                }
            };
            IngestCheckpoint::known(
                origin,
                plan.stream.clone(),
                plan.journal_epoch,
                (txid, seq),
                at,
                (plan.processed_until, plan.written_at),
            )
        }
    }
    .map_err(|e| StartupError::Checkpoint(e.to_string()))
}

/// Startup gate: mapping_v then unclean → rollback plan (caller applies on journal).
pub async fn check_or_plan_rollback(
    client: &Client,
    stream: &str,
) -> Result<Option<UncleanRollbackPlan>, StartupError> {
    require_mapping_compatible(client).await?;
    if !clickhouse_is_unclean(client).await? {
        return Ok(None);
    }
    let plan = fetch_overlap_checkpoint(client, stream).await?;
    refuse_unclean(true, plan).map(|()| None)
}

/// The start decision once ClickHouse answered: clean starts; unclean
/// refuses with a decodable rollback plan, or without one when none exists.
/// Restore applies the plan to the journal cursor; the replay up to the
/// covered cut is then `already_covered` (4-07 S18).
pub fn refuse_unclean(
    unclean: bool,
    plan: Option<UncleanRollbackPlan>,
) -> Result<(), StartupError> {
    if !unclean {
        return Ok(());
    }
    let plan =
        plan.ok_or_else(|| StartupError::Checkpoint("unclean but no overlap checkpoint".into()))?;
    // Validate the plan decodes before refusing start.
    let _ = plan_to_checkpoint(&plan)?;
    Err(StartupError::Unclean {
        plan: Box::new(plan),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_constant_is_ten_minutes() {
        assert_eq!(CHECKPOINT_OVERLAP, Duration::minutes(10));
    }

    #[test]
    fn mapping_too_new_message() {
        let err = StartupError::MappingTooNew { data: 2, worker: 1 };
        assert!(err.to_string().contains("refusing start"));
    }
}
