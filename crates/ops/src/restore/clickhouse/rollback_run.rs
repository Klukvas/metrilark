//! The cursor rollback as one operation: take the leader key, read the
//! facts, decide, write, release (ADR-0006 §10 step 4, 4-07 S23b).
use super::ChRestoreError;
use super::rollback::{Lineage, Rollback, lineage, plan_rollback};
use crate::restore::journal::rollback::{CursorLead, RollbackError};
use chrono::{DateTime, Utc};
use metrilark_processing::{ConsumerCursor, UncleanRollbackPlan};
use sqlx::PgPool;

/// The whole rollback under the key: take it, read the facts, decide, write.
#[derive(Debug)]
pub struct RollbackRun {
    /// `None` while the facts were not read (key refused, journal unreadable).
    pub lineage: Option<Lineage>,
    /// What was written or kept; a refusal is [`ChRestoreError::Refused`].
    pub outcome: Result<Rollback, ChRestoreError>,
}

pub async fn roll_back(
    journal: &PgPool,
    plan: &UncleanRollbackPlan,
    ledger: &ConsumerCursor,
    started_at: DateTime<Utc>,
) -> RollbackRun {
    let mut lead = match CursorLead::take(journal).await {
        Ok(lead) => lead,
        Err(error) => return stopped(None, error),
    };
    let run = decide_and_write(&mut lead, plan, ledger, started_at).await;
    lead.release().await;
    run
}

/// Continue under the key acquired *before* loading the copy. Read fresh
/// facts again because the load and registry pass can take hours.
pub async fn decide_and_write(
    lead: &mut CursorLead,
    plan: &UncleanRollbackPlan,
    ledger: &ConsumerCursor,
    started_at: DateTime<Utc>,
) -> RollbackRun {
    let facts = match lead.facts().await {
        Ok(facts) => facts,
        Err(error) => return stopped(None, error),
    };
    let lineage = Some(lineage(plan, &facts));
    // Whether a replay already happened is the caller's audit check
    // (`refuse_after_replay`): the live watermark cannot tell, since the
    // journal kept processing until step 1. A checkpoint written after the
    // restore began cannot be the copy's.
    let planned = if plan.processed_until >= started_at {
        Err(ChRestoreError::Refused("checkpoint_after_restore_start"))
    } else {
        plan_rollback(plan, ledger, &facts)
    };
    let rollback = match planned {
        Ok(rollback) => rollback,
        Err(error) => {
            return RollbackRun {
                lineage,
                outcome: Err(error),
            };
        }
    };
    if let Rollback::Write(target) = &rollback {
        match lead.apply(&facts, target).await {
            Ok(true) => {}
            Ok(false) => return stopped(lineage, RollbackError::CursorMissing),
            Err(error) => return stopped(lineage, error),
        }
    }
    RollbackRun {
        lineage,
        outcome: Ok(rollback),
    }
}

/// A worker that runs is a refusal the operator fixes; the rest is a break.
fn stopped(lineage: Option<Lineage>, error: RollbackError) -> RollbackRun {
    let error = match error {
        RollbackError::WorkerRunning => ChRestoreError::Refused("restore_worker_running"),
        RollbackError::FactsChanged => ChRestoreError::Refused("journal_rollback_facts_changed"),
        RollbackError::MaintenanceNotPaused => {
            ChRestoreError::Refused("journal_maintenance_not_paused")
        }
        RollbackError::CleanupStaged => ChRestoreError::Refused("journal_cleanup_staged"),
        other => ChRestoreError::Journal(other.code()),
    };
    RollbackRun {
        lineage,
        outcome: Err(error),
    }
}
