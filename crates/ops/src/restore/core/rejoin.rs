//! Return of a slot to the dataset (ADR-0001 §4 step 9, §4а): the old
//! primary is retired for good once its fence is positive; it comes back
//! only as a wiped slot rebuilt by a fresh `pg_basebackup` from the latest
//! activated writer, taken after that activation, with a new incarnation and
//! assignment. The old disk, a snapshot or `pg_rewind` never become eligible.
//! The result is a [`Candidate`] for [`super::allocator::register`]; the
//! provider fencing and the runbook are 4-08.

use super::allocator::{AllocatorError, Candidate, Meta, Phase};
use super::host_record::{self, HostRecord, HostRecords, Slot, State};
use super::promote_actor::FenceReceipt;
use uuid::Uuid;

/// The rebuilt volume, as the operator reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebuiltVolume {
    pub slot: Slot,
    pub incarnation: Uuid,
    /// The registered slot was wiped before the base backup.
    pub wiped: bool,
    /// The activation of the writer the base backup was taken from.
    pub basebackup_activation: Uuid,
    /// The base backup's start LSN on that writer.
    pub basebackup_start_lsn: u64,
}

/// What a rejoin is checked against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejoinFacts<'a> {
    pub meta: &'a Meta,
    /// The LSN at which the current writer was activated (its publish).
    pub activation_lsn: u64,
    /// The slot's record as read before the wipe; `None` for a slot never used.
    pub previous: Option<&'a HostRecord>,
    pub volume: &'a RebuiltVolume,
    pub assignment: Uuid,
    /// The dataset's e1 receipt digest, from the active writer's record.
    pub receipt_sha256: String,
}

/// Retires the old writer's record after a positive fence of this exact
/// writer; a repeat returns the retired record.
pub async fn retire_fenced(
    record: &impl HostRecords,
    fence: &FenceReceipt,
) -> Result<HostRecord, AllocatorError> {
    let current = record
        .read_record()
        .await?
        .ok_or(AllocatorError::Refused("host_record_missing"))?;
    if current.slot != fence.fenced_slot || current.activation != fence.fenced_activation {
        return Err(AllocatorError::Refused("fence_of_another_writer"));
    }
    let retired = host_record::retire(&current)?;
    if retired != current {
        record.replace_record(&retired).await?;
    }
    Ok(retired)
}

/// The candidate a rebuilt slot may register as, or why it may not.
pub fn plan_rejoin(facts: &RejoinFacts<'_>) -> Result<Candidate, AllocatorError> {
    let (meta, volume) = (facts.meta, facts.volume);
    if meta.phase != Phase::Active {
        return Err(AllocatorError::Refused("parent_not_active"));
    }
    if volume.slot == meta.active_slot {
        return Err(AllocatorError::Refused("slot_is_active"));
    }
    if facts
        .previous
        .is_some_and(|previous| previous.state != State::Retired)
    {
        return Err(AllocatorError::Refused("old_writer_not_retired"));
    }
    let reused = !volume.wiped
        || volume.incarnation == meta.incarnation
        || facts
            .previous
            .is_some_and(|previous| previous.volume_incarnation == volume.incarnation);
    if reused {
        return Err(AllocatorError::Refused("volume_not_fresh"));
    }
    if volume.basebackup_activation != meta.activation
        || volume.basebackup_start_lsn < facts.activation_lsn
    {
        return Err(AllocatorError::Refused("stale_basebackup"));
    }
    let assignment_reused = meta.assignment == Some(facts.assignment)
        || facts
            .previous
            .is_some_and(|previous| previous.assignment == Some(facts.assignment));
    if assignment_reused {
        return Err(AllocatorError::Refused("assignment_reused"));
    }
    Ok(Candidate {
        target: volume.slot,
        target_incarnation: volume.incarnation,
        assignment: facts.assignment,
        // CAS on the registration the primary carries now (NULL = none).
        expected_assignment: meta.assignment,
        receipt_sha256: facts.receipt_sha256.clone(),
    })
}

#[cfg(test)]
#[path = "rejoin_tests.rs"]
mod tests;
