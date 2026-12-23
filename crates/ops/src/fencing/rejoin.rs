//! The operator's rejoin of a retired slot (ADR-0001 §4 step 9, §4а) on the
//! 4-07 core (`restore::core::rejoin`): the old writer's node stays fenced
//! (the failover's fence is taken as it is) and its record is retired, the
//! node is opened for its rebuild, its volume is wiped, and the slot comes
//! back only from a fresh `pg_basebackup` of the latest active writer, on a
//! new volume incarnation with a new assignment, registered through the
//! allocator. The rebuild adapter has no rewind, snapshot or old-disk path.
//!
//! The retired record and then the candidate survive the wipe in the
//! operator's state directory ([`RetiredSnapshot`]), so a run that stopped
//! anywhere resumes: from the old writer's record, from an empty slot with
//! the snapshot, or from the registered `eligible` record of this
//! assignment (the slot's record directory is one path throughout). After
//! the register the node is readmitted as a standby.
//!
//! One operator host runs rejoins: the snapshot's flock and the slot's
//! record lock, both held for the whole run, exclude a second run there,
//! not on another machine.

use std::future::Future;

use uuid::Uuid;

use super::provider::{ProviderFence, admit_peer, fence_writer, open_rebuild, readmit_node};
use super::snapshot::{RejoinState, RetiredSnapshot};
use super::{Deadlines, Stopped};
use crate::restore::core::allocator::{self, Candidate, JournalPrimary, JournalTarget, Meta};
use crate::restore::core::host_record::{HostRecord, HostRecords, RecordLock, Slot, State};
use crate::restore::core::rejoin::{RebuiltVolume, RejoinFacts, plan_rejoin, retire_fenced};

/// The node of the slot being rebuilt.
pub trait SlotRebuild {
    /// Destroys the slot's volume, its PGDATA and host record included.
    fn wipe(
        &mut self,
        slot: Slot,
        operation: Uuid,
    ) -> impl Future<Output = Result<(), Stopped>> + Send;
    /// `pg_basebackup` of the writer on `source` into the wiped `slot`, on
    /// a new volume incarnation; reports what it was taken from.
    fn basebackup(
        &mut self,
        slot: Slot,
        source: Slot,
        operation: Uuid,
    ) -> impl Future<Output = Result<RebuiltVolume, Stopped>> + Send;
}

/// The node of the slot being rejoined, asked to stop its writers.
///
/// The node retires an active host record only on its own proof that its
/// writers are closed: `rejoin.closed` written by `stop-writers` of the
/// SAME operation as the rejoin, and no application nor the slot's
/// journal-guard running (`host::session`, review of S19d, F1). The real
/// adapter ([`super::node::NodeStop`]) runs `NodeStep::StopWriters` on
/// `slot`'s node with `operation` and takes only the node's done line
/// naming that step, slot and operation as success. `stop-writers` is idempotent on the node (it
/// stops what runs, writes the marker again), so a run repeated after a
/// lost answer is answered `done` again, never "already closed". A node
/// refusal (`NodeError::Refused`) is `Stopped::Closed(code)` and is not
/// retried by the operator; an unreachable or retry-able node is
/// `Stopped::Retry(code)`.
pub trait WriterStop {
    fn stop_writers(
        &mut self,
        slot: Slot,
        operation: Uuid,
    ) -> impl Future<Output = Result<(), Stopped>> + Send;
}

/// One rejoin.
#[derive(Debug)]
pub struct Rejoin<'a, R = RecordLock> {
    pub operation: Uuid,
    /// The slot to rebuild.
    pub slot: Slot,
    /// Its host record, the same directory before and after the wipe,
    /// locked by the caller for the whole run.
    pub record: &'a R,
    /// What survives the wipe, outside the slot's volume.
    pub snapshot: &'a RetiredSnapshot,
    pub assignment: Uuid,
    /// The LSN at which the current writer was activated.
    pub activation_lsn: u64,
    /// The dataset's e1 receipt digest, from the active writer's record.
    pub receipt_sha256: String,
    pub deadlines: Deadlines,
}

// By hand: a derive would ask `R: Clone` of the record behind the reference.
impl<R> Clone for Rejoin<'_, R> {
    fn clone(&self) -> Self {
        Self {
            receipt_sha256: self.receipt_sha256.clone(),
            ..*self
        }
    }
}

/// Fence → stop the node's writers → retire → snapshot → open for rebuild → wipe → rebuild peer →
/// base backup → snapshot the candidate → register → readmit → drop the
/// snapshot; returns the `eligible` record of the rebuilt slot.
pub async fn rejoin(
    primary: &mut impl JournalPrimary,
    target: &mut impl JournalTarget,
    provider: &mut impl ProviderFence,
    writers: &mut impl WriterStop,
    rebuild: &mut impl SlotRebuild,
    plan: &Rejoin<'_, impl HostRecords>,
) -> Result<HostRecord, Stopped> {
    let _running = plan.snapshot.lock()?;
    let meta = primary.meta().await?;
    if plan.slot == meta.active_slot {
        return Err(Stopped::Closed("slot_is_active"));
    }
    let saved = plan.snapshot.read()?;
    if saved.as_ref().is_some_and(|state| {
        (state.operation, state.assignment) != (plan.operation, plan.assignment)
    }) {
        return Err(Stopped::Closed("rejoin_snapshot_of_another_operation"));
    }
    let current = plan.record.read_record().await?;
    let state = match (current, saved) {
        (Some(current), saved) if current.state == State::Eligible => {
            return registered(primary, target, provider, &meta, current, saved, plan).await;
        }
        (
            Some(_),
            Some(RejoinState {
                candidate: Some(_), ..
            }),
        ) => return Err(Stopped::Closed("rejoin_snapshot_disagrees")),
        (Some(old), _) => retire(provider, writers, &meta, &old, plan).await?,
        (None, Some(saved)) => saved,
        (None, None) => return Err(Stopped::Closed("old_record_missing")),
    };
    let candidate = match state.candidate {
        // The base backup is done: the volume is the one the candidate names.
        Some(candidate) => candidate,
        None => rebuild_slot(provider, rebuild, &meta, &state.retired, plan).await?,
    };
    let eligible = allocator::register(primary, target, plan.record, &candidate).await?;
    finish(provider, plan).await?;
    Ok(eligible)
}

/// Readmits the registered node, then drops the snapshot.
async fn finish(
    provider: &mut impl ProviderFence,
    plan: &Rejoin<'_, impl HostRecords>,
) -> Result<(), Stopped> {
    readmit_node(provider, plan.slot, plan.operation, &plan.deadlines).await?;
    plan.snapshot.remove()
}

/// The old writer's node fenced (by this rejoin or by the failover that
/// activated the current writer), its writers stopped by this rejoin's
/// operation, its record retired, and the retired record saved before
/// anything is wiped.
///
/// The stop comes after the fence (a writer that survives the stop still
/// cannot reach the new writer) and before the retire, which the node
/// refuses without it. It is sent whenever the retire runs, an already
/// retired record included (decision D2): something may have started an
/// application since the earlier run, and the stop is idempotent on the
/// node. A node refusal here leaves the record, the snapshot and the slot
/// untouched.
async fn retire(
    provider: &mut impl ProviderFence,
    writers: &mut impl WriterStop,
    meta: &Meta,
    old: &HostRecord,
    plan: &Rejoin<'_, impl HostRecords>,
) -> Result<RejoinState, Stopped> {
    if old.slot != plan.slot {
        return Err(Stopped::Closed("record_of_another_slot"));
    }
    let fence = fence_writer(
        provider,
        old,
        meta.active_slot,
        plan.operation,
        meta.operation,
        &plan.deadlines,
    )
    .await?;
    writers.stop_writers(plan.slot, plan.operation).await?;
    let retired = retire_fenced(plan.record, &fence).await?;
    let state = RejoinState {
        operation: plan.operation,
        assignment: plan.assignment,
        retired,
        candidate: None,
    };
    plan.snapshot.write(&state)?;
    Ok(state)
}

/// Opens the fenced node, wipes it, takes the base backup and saves the
/// candidate it registers as.
async fn rebuild_slot(
    provider: &mut impl ProviderFence,
    rebuild: &mut impl SlotRebuild,
    meta: &Meta,
    retired: &HostRecord,
    plan: &Rejoin<'_, impl HostRecords>,
) -> Result<Candidate, Stopped> {
    open_rebuild(
        provider,
        plan.slot,
        plan.operation,
        meta.operation,
        &plan.deadlines,
    )
    .await?;
    rebuild.wipe(plan.slot, plan.operation).await?;
    admit_peer(provider, plan.slot, plan.operation, &plan.deadlines).await?;
    let volume = rebuild
        .basebackup(plan.slot, meta.active_slot, plan.operation)
        .await?;
    let candidate = plan_rejoin(&RejoinFacts {
        meta,
        activation_lsn: plan.activation_lsn,
        previous: Some(retired),
        volume: &volume,
        assignment: plan.assignment,
        receipt_sha256: plan.receipt_sha256.clone(),
    })?;
    plan.snapshot.write(&RejoinState {
        operation: plan.operation,
        assignment: plan.assignment,
        retired: retired.clone(),
        candidate: Some(candidate.clone()),
    })?;
    Ok(candidate)
}

/// The slot already holds an `eligible` record. With the snapshot's
/// candidate it is a stop after the record was written: the register's
/// exact retry proves it again, then the snapshot goes. Without a snapshot
/// the rejoin finished earlier if the primary carries this assignment.
async fn registered(
    primary: &mut impl JournalPrimary,
    target: &mut impl JournalTarget,
    provider: &mut impl ProviderFence,
    meta: &Meta,
    current: HostRecord,
    saved: Option<RejoinState>,
    plan: &Rejoin<'_, impl HostRecords>,
) -> Result<HostRecord, Stopped> {
    if current.assignment != Some(plan.assignment) {
        return Err(Stopped::Closed("slot_holds_another_candidate"));
    }
    match saved {
        Some(RejoinState {
            candidate: Some(candidate),
            ..
        }) => {
            let eligible = allocator::register(primary, target, plan.record, &candidate).await?;
            finish(provider, plan).await?;
            Ok(eligible)
        }
        Some(_) => Err(Stopped::Closed("rejoin_snapshot_disagrees")),
        None => {
            let carried = meta.designated_target == Some(current.slot)
                && meta.target_incarnation == Some(current.volume_incarnation)
                && meta.assignment == Some(plan.assignment);
            if carried {
                readmit_node(provider, plan.slot, plan.operation, &plan.deadlines).await?;
                Ok(current)
            } else {
                Err(Stopped::Closed("slot_holds_another_candidate"))
            }
        }
    }
}

#[cfg(test)]
mod tests;
