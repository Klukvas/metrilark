//! The processing cursor after a ClickHouse restore (ADR-0006 §10 step 4,
//! ADR-0001 §4а/§8): where the worker starts and which certificate its
//! cursor carries there. Pure; the write is `restore::journal::rollback`
//! under the journal `failover` login and the worker's leader key.
//!
//! Only one journal lineage can be rebased with what exists: the journal
//! the copy was taken from, unchanged (same dataset, activation and epoch
//! in the checkpoint, the meta and the cursor). Its rebase is the identity,
//! cut at the monotone highwater H: a position above H clamps to H, which
//! only replays more. A forked journal needs the verified post-promotion
//! cut of steps 7–8 (S23c); without it the decision is a refusal, never a
//! made-up cut.
//!
//! The cursor only ever moves down. A target above the cursor, or at it,
//! leaves the row alone: lifting it would skip records the worker has not
//! processed, and a rerun after a crash must find its own work done.
use super::ChRestoreError;
use super::checkpoint::{WorkerStart, consumer_cursor, worker_start};
use chrono::{DateTime, Utc};
use metrilark_processing::checkpoint::PositionKind;
use metrilark_processing::{
    ConsumerCursor, FrozenCutView, JournalPos, RestoreOrigin, RestorePositionError,
    UncleanRollbackPlan,
};

/// The journal's own account of itself, read under the leader lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalFacts {
    /// `journal_meta`: the active dataset and activation.
    pub origin: RestoreOrigin,
    pub epoch: i32,
    pub cursor_origin: RestoreOrigin,
    pub cursor_epoch: i32,
    pub cursor_position: Option<JournalPos>,
    /// `None` for a bootstrap or restore-floor cursor.
    pub cursor_closed_h: Option<u64>,
    /// The cursor's watermark: every event accepted before it is processed.
    pub cursor_processed_until: Option<DateTime<Utc>>,
    /// The monotone processed highwater H; `None` while nothing was processed.
    pub highwater_position: Option<JournalPos>,
    pub highwater_closed_h: Option<u64>,
}

/// Whether the copy's journal is the journal the restore found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lineage {
    Unchanged,
    /// A promotion or epoch change happened after the copy.
    Forked,
}

pub fn lineage(plan: &UncleanRollbackPlan, facts: &JournalFacts) -> Lineage {
    let same_origin = plan.dataset_id == facts.origin.dataset_id
        && plan.activation_id == facts.origin.activation_id
        && i64::from(plan.journal_epoch) == i64::from(facts.epoch);
    let cursor_in_step = facts.cursor_origin == facts.origin && facts.cursor_epoch == facts.epoch;
    if same_origin && cursor_in_step {
        Lineage::Unchanged
    } else {
        Lineage::Forked
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Certificate {
    /// Nothing processed: bottom of epoch 1.
    Bootstrap,
    /// A processed position; its `closed_h` is a horizon that only grows, so
    /// an older position keeps a true, if later, one.
    Processed { closed_h: u64 },
}

impl Certificate {
    pub fn kind(self) -> &'static str {
        match self {
            Self::Bootstrap => "bootstrap",
            Self::Processed { .. } => "processed",
        }
    }

    pub fn closed_h(self) -> Option<u64> {
        match self {
            Self::Bootstrap => None,
            Self::Processed { closed_h } => Some(closed_h),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampState {
    Bottom,
    Known,
    /// The position is valid but its `accepted_at` is not known: the first
    /// cycle skips time pruning.
    RestoredMissing,
}

impl TimestampState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bottom => "bottom",
            Self::Known => "known",
            Self::RestoredMissing => "restored_missing",
        }
    }
}

/// The columns the `failover` login may write, set in one statement so the
/// cursor's check constraints see a consistent row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorTarget {
    pub origin: RestoreOrigin,
    pub epoch: i32,
    pub position: Option<JournalPos>,
    pub accepted_at: Option<DateTime<Utc>>,
    pub processed_until: Option<DateTime<Utc>>,
    pub certificate: Certificate,
    pub timestamp_state: TimestampState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepReason {
    /// The cursor already sits on the target.
    AtTarget,
    /// The cursor is below the target: replay starts lower than needed.
    BelowTarget,
}

impl KeepReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AtTarget => "at_target",
            Self::BelowTarget => "below_target",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rollback {
    Write(CursorTarget),
    Keep(KeepReason),
}

/// The ledger's position as a consumer of the journal. Its own, transactional
/// one: the worker never starts above it.
pub fn ledger_consumer(
    origin: RestoreOrigin,
    txid: Option<i64>,
    seq: Option<i64>,
) -> Result<ConsumerCursor, ChRestoreError> {
    let position = match (txid, seq) {
        (Some(txid), Some(seq)) => Some(JournalPos::new(
            u64::try_from(txid)
                .map_err(|_| ChRestoreError::Refused("ledger_cursor_out_of_range"))?,
            seq,
        )),
        (None, None) => None,
        _ => return Err(ChRestoreError::Refused("ledger_cursor_out_of_range")),
    };
    Ok(ConsumerCursor {
        origin,
        position,
        // The control plane's cursor carries no accepted_at to prune by.
        accepted_at_present: false,
    })
}

/// Once a `before_replay` of this copy is on record as complete since the
/// restore began, the operator may have run the worker's replay: rolling
/// back again would replay it all once more and throw away work
/// `after-replay` stands on. The evidence is the audit trail
/// (`ch_before_replay_done`), not the live watermark: the journal is not
/// restored, so a worker that ran before step 1 already left a watermark
/// past `--started-at` on the very first run. A crash between the cursor
/// write and the complete row leaves no row, so the rerun is let through
/// and finds its own write (`AtTarget`).
pub fn refuse_after_replay(before_replay_done: bool) -> Result<(), ChRestoreError> {
    if before_replay_done {
        Err(ChRestoreError::Refused("replay_already_done"))
    } else {
        Ok(())
    }
}

/// The identity cut of an unchanged journal: parent and child are one, C is H
/// and no suffix is invented, so a position above H clamps down to it.
fn identity_cut(facts: &JournalFacts, certified: JournalPos) -> FrozenCutView {
    FrozenCutView {
        parent: facts.origin,
        child: facts.origin,
        certified,
        suffix: Vec::new(),
    }
}

/// Where the cursor goes, or why it must not be touched.
pub fn plan_rollback(
    plan: &UncleanRollbackPlan,
    ledger: &ConsumerCursor,
    facts: &JournalFacts,
) -> Result<Rollback, ChRestoreError> {
    if lineage(plan, facts) == Lineage::Forked {
        return Err(ChRestoreError::Refused("restore_cut_unavailable"));
    }
    // An empty journal has no cut for worker_start to validate. A foreign
    // ledger must still stop the restore, even when both positions are null.
    if ledger.origin != facts.origin {
        return Err(RestorePositionError::OriginClosed.into());
    }
    let Some(certified) = facts.highwater_position else {
        // Nothing was ever processed: the cursor is at the bottom already or
        // the journal is not the copy's.
        return if plan.position_kind == PositionKind::BootstrapBottom
            && facts.cursor_position.is_none()
        {
            Ok(Rollback::Keep(KeepReason::AtTarget))
        } else {
            Err(ChRestoreError::Refused("cursor_highwater_bottom"))
        };
    };
    let start = worker_start(plan, ledger, &identity_cut(facts, certified))?;
    target(plan, &start, facts)
}

fn target(
    plan: &UncleanRollbackPlan,
    start: &WorkerStart,
    facts: &JournalFacts,
) -> Result<Rollback, ChRestoreError> {
    if let Some(kept) = keep(start.worker, facts.cursor_position) {
        return Ok(Rollback::Keep(kept));
    }
    let own = consumer_cursor(plan)?.position;
    let (certificate, timestamp_state, accepted_at) = match start.worker {
        None => (certificate_at_bottom(facts)?, TimestampState::Bottom, None),
        Some(_) => {
            let closed_h = facts
                .cursor_closed_h
                .or(facts.highwater_closed_h)
                .ok_or(ChRestoreError::Refused("cursor_certificate_unavailable"))?;
            // The checkpoint's own accepted_at belongs to its own position only.
            match plan.accepted_at {
                Some(at) if start.worker == own && plan.position_kind == PositionKind::Known => (
                    Certificate::Processed { closed_h },
                    TimestampState::Known,
                    Some(at),
                ),
                _ => (
                    Certificate::Processed { closed_h },
                    TimestampState::RestoredMissing,
                    None,
                ),
            }
        }
    };
    // The checkpoint's watermark describes the checkpoint's position; a lower
    // one (the ledger's, or a clamp) gets none rather than a later claim.
    let processed_until =
        (start.worker.is_some() && start.worker == own).then_some(plan.processed_until);
    Ok(Rollback::Write(CursorTarget {
        origin: facts.origin,
        epoch: facts.epoch,
        position: start.worker,
        accepted_at,
        processed_until,
        certificate,
        timestamp_state,
    }))
}

/// `Some` when the cursor is not above the target: nothing to lower.
fn keep(target: Option<JournalPos>, cursor: Option<JournalPos>) -> Option<KeepReason> {
    match (target, cursor) {
        (None, None) => Some(KeepReason::AtTarget),
        (Some(target), Some(cursor)) if target == cursor => Some(KeepReason::AtTarget),
        (Some(target), Some(cursor)) if target > cursor => Some(KeepReason::BelowTarget),
        (Some(_), None) => Some(KeepReason::BelowTarget),
        _ => None,
    }
}

/// A bootstrap certificate exists for epoch 1 only; a later epoch needs a
/// restore-floor receipt that only a promotion issues.
fn certificate_at_bottom(facts: &JournalFacts) -> Result<Certificate, ChRestoreError> {
    if facts.epoch == 1 {
        Ok(Certificate::Bootstrap)
    } else {
        Err(ChRestoreError::Refused("cursor_certificate_unavailable"))
    }
}

#[cfg(test)]
#[path = "rollback_tests.rs"]
mod tests;
