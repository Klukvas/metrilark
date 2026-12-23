//! Step 4: the CH checkpoint row with `written_at ≤ max(written_at) − 10 min`
//! (the FREEZE/raw overlap), then its independent normalization against the
//! immutable post-promotion cut, and only then `min` with the ledger's own
//! normalized position (ADR-0006 §10 step 4, ADR-0001 §4а/§8).
//!
//! The cut and the ledger cursor come from `restore run` (S23), which also
//! writes the worker's start under the failover leader lock; here nothing is
//! written. An unbound, foreign or sibling origin is a STOP before any tuple
//! comparison (`RestorePositionError::OriginClosed`).
use super::ChRestoreError;
use clickhouse::Client;
use metrilark_processing::checkpoint::PositionKind;
use metrilark_processing::{
    ConsumerCursor, FrozenCutView, JournalPos, NormalizedCursor, RestoreOrigin, StartupError,
    UncleanRollbackPlan, fetch_overlap_checkpoint, normalize_then_worker_min,
};

pub async fn select_checkpoint(
    client: &Client,
    stream: &str,
) -> Result<UncleanRollbackPlan, ChRestoreError> {
    fetch_overlap_checkpoint(client, stream)
        .await?
        .ok_or(ChRestoreError::NoCheckpoint)
}

/// The checkpoint row as a consumer cursor of its own origin.
pub fn consumer_cursor(plan: &UncleanRollbackPlan) -> Result<ConsumerCursor, ChRestoreError> {
    let position = match plan.position_kind {
        PositionKind::BootstrapBottom => None,
        PositionKind::Known | PositionKind::RestoredMissing => {
            let (Some(txid), Some(seq)) = (plan.journal_txid, plan.journal_seq) else {
                return Err(ChRestoreError::Startup(StartupError::Checkpoint(
                    "exact position without txid/seq".into(),
                )));
            };
            Some(JournalPos::new(txid, seq))
        }
    };
    Ok(ConsumerCursor {
        origin: RestoreOrigin {
            dataset_id: plan.dataset_id,
            activation_id: plan.activation_id,
        },
        position,
        accepted_at_present: plan.accepted_at.is_some(),
    })
}

/// Both consumers normalized on their own, then the worker's start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerStart {
    pub clickhouse: NormalizedCursor,
    pub ledger: NormalizedCursor,
    /// `None`: the bottom of the child — replay from its start.
    pub worker: Option<JournalPos>,
}

pub fn worker_start(
    plan: &UncleanRollbackPlan,
    ledger: &ConsumerCursor,
    cut: &FrozenCutView,
) -> Result<WorkerStart, ChRestoreError> {
    let clickhouse = consumer_cursor(plan)?;
    let (clickhouse, ledger, worker) = normalize_then_worker_min(&clickhouse, ledger, cut)?;
    Ok(WorkerStart {
        clickhouse,
        ledger,
        worker,
    })
}

#[cfg(test)]
#[path = "checkpoint_tests.rs"]
mod tests;
