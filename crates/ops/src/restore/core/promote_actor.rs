//! Physical promotion through the fixed local actor (ADR-0001 §4 step 4,
//! §4а «Источник fork evidence и physical promotion»).
//!
//! The actor is the OS account that owns one registered PGDATA; the trusted
//! CLI reaches it through a local allowlisted adapter (4-08 builds the real
//! one, this module is its shared core). It may only run `pg_ctl promote -D`
//! on one of the two fixed PGDATA paths and read identity and status from
//! local control and history files; no SQL `pg_promote`, no other path or
//! command. Before the call: a durable `consuming` record of this operation,
//! a trusted fence receipt of the old writer and a drain receipt of every SQL
//! writer. After it: the child's system identifier, timeline and fork LSN
//! complete a receipt written once, before reserve, publish and admission.
//! A rerun of the same operation only reads back; a mismatch is CLOSED.

use std::future::Future;

use super::host_record::{HostRecord, Slot, State};
use uuid::Uuid;

/// The registered PGDATA of slot a, on the journal LV `/srv/journal` (4-09).
pub const PGDATA_SLOT_A: &str = "/srv/journal/slot_a/pgdata";
/// The registered PGDATA of slot b.
pub const PGDATA_SLOT_B: &str = "/srv/journal/slot_b/pgdata";
/// The service account that owns a slot's PGDATA; the adapter checks the
/// OS peer of its IPC against it.
pub const SERVICE_SLOT_A: &str = "metrilark-journal-a";
pub const SERVICE_SLOT_B: &str = "metrilark-journal-b";

/// One of the two fixed PGDATA directories. No other path can be named:
/// the type has no constructor from a string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pgdata(Slot);

impl Pgdata {
    pub const fn of(slot: Slot) -> Self {
        Self(slot)
    }

    pub const fn slot(self) -> Slot {
        self.0
    }

    pub const fn path(self) -> &'static str {
        match self.0 {
            Slot::A => PGDATA_SLOT_A,
            Slot::B => PGDATA_SLOT_B,
        }
    }

    pub const fn service(self) -> &'static str {
        match self.0 {
            Slot::A => SERVICE_SLOT_A,
            Slot::B => SERVICE_SLOT_B,
        }
    }

    /// The only command the adapter may run for this slot.
    pub fn command(self) -> [&'static str; 4] {
        ["pg_ctl", "promote", "-D", self.path()]
    }
}

/// The cluster as the actor reads it from `global/pg_control` and the
/// timeline history files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClusterStatus {
    /// The OS peer that answered; must be the slot's service account.
    pub peer_service: String,
    pub system_identifier: u64,
    pub in_recovery: bool,
    pub timeline: u32,
    /// The switch point of the newest history file; `None` before promotion.
    pub fork_lsn: Option<String>,
}

/// The old writer is fenced for this operation (ADR-0001 §4 step 3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FenceReceipt {
    pub operation: Uuid,
    pub fenced_slot: Slot,
    pub fenced_activation: Uuid,
}

/// Every SQL writer, application and pool is closed and drained.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrainReceipt {
    pub operation: Uuid,
}

/// Identities frozen before promotion: the candidate's cluster as it was
/// registered, and the parent it replays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrozenCandidate {
    pub system_identifier: u64,
    pub parent_timeline: u32,
}

/// What the promotion proves; it goes into the reserve evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromotionReceipt {
    pub operation: Uuid,
    pub assignment: Uuid,
    pub dataset: Uuid,
    pub parent_generation: i32,
    pub parent_activation: Uuid,
    pub slot: Slot,
    pub target_incarnation: Uuid,
    pub system_identifier: u64,
    pub parent_timeline: u32,
    pub child_timeline: u32,
    pub fork_lsn: String,
}

/// Why promotion did not happen or did not prove itself. Static codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromoteError {
    Refused(&'static str),
    /// The actor or its receipt store failed; nothing is assumed.
    Actor(&'static str),
}

impl PromoteError {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Refused(code) | Self::Actor(code) => code,
        }
    }
}

/// The local adapter. Its implementation owns the IPC, the peer check and
/// the create-once receipt file with file and directory fsync.
pub trait LocalActor {
    fn status(
        &mut self,
        pgdata: Pgdata,
    ) -> impl Future<Output = Result<ClusterStatus, PromoteError>> + Send;
    fn promote(&mut self, pgdata: Pgdata) -> impl Future<Output = Result<(), PromoteError>> + Send;
    fn receipt(
        &mut self,
        operation: Uuid,
    ) -> impl Future<Output = Result<Option<PromotionReceipt>, PromoteError>> + Send;
    /// Create-once: an existing receipt with other content is an error.
    fn write_receipt(
        &mut self,
        receipt: &PromotionReceipt,
    ) -> impl Future<Output = Result<(), PromoteError>> + Send;
}

/// The checks before the actor may run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preconditions<'a> {
    pub record: &'a HostRecord,
    pub operation: Uuid,
    pub fence: Option<&'a FenceReceipt>,
    pub drain: Option<&'a DrainReceipt>,
    pub frozen: &'a FrozenCandidate,
}

/// Promotes the consuming target once and returns the completed receipt; a
/// rerun of the same operation returns the stored receipt after a readback.
pub async fn promote(
    actor: &mut impl LocalActor,
    checks: Preconditions<'_>,
) -> Result<PromotionReceipt, PromoteError> {
    check_preconditions(&checks)?;
    let pgdata = Pgdata::of(checks.record.slot);
    if let Some(stored) = actor.receipt(checks.operation).await? {
        return readback(actor, pgdata, &checks, stored).await;
    }
    let before = actor.status(pgdata).await?;
    check_identity(pgdata, &before, checks.frozen)?;
    if !before.in_recovery {
        // Promoted without a receipt of this operation: not ours to complete.
        return Err(PromoteError::Refused("already_promoted"));
    }
    actor.promote(pgdata).await?;
    let after = actor.status(pgdata).await?;
    let receipt = complete(&checks, &after)?;
    actor.write_receipt(&receipt).await?;
    Ok(receipt)
}

fn check_preconditions(checks: &Preconditions<'_>) -> Result<(), PromoteError> {
    let record = checks.record;
    if record.state != State::Consuming || record.operation != Some(checks.operation) {
        return Err(PromoteError::Refused("no_consume"));
    }
    let fenced = checks.fence.is_some_and(|fence| {
        fence.operation == checks.operation
            && fence.fenced_slot != record.slot
            && fence.fenced_activation == record.activation
    });
    if !fenced {
        return Err(PromoteError::Refused("no_fence"));
    }
    if checks
        .drain
        .is_none_or(|drain| drain.operation != checks.operation)
    {
        return Err(PromoteError::Refused("no_drain"));
    }
    Ok(())
}

fn check_identity(
    pgdata: Pgdata,
    status: &ClusterStatus,
    frozen: &FrozenCandidate,
) -> Result<(), PromoteError> {
    if status.peer_service != pgdata.service() {
        return Err(PromoteError::Refused("wrong_peer"));
    }
    if status.system_identifier != frozen.system_identifier {
        return Err(PromoteError::Refused("wrong_pgdata"));
    }
    Ok(())
}

/// The child must be out of recovery on a timeline above the parent's, with
/// its fork point read from the new history file.
fn complete(
    checks: &Preconditions<'_>,
    after: &ClusterStatus,
) -> Result<PromotionReceipt, PromoteError> {
    let record = checks.record;
    check_identity(Pgdata::of(record.slot), after, checks.frozen)?;
    let child = (!after.in_recovery && after.timeline > checks.frozen.parent_timeline)
        .then_some(after.timeline);
    let (Some(child_timeline), Some(fork_lsn)) = (child, after.fork_lsn.clone()) else {
        return Err(PromoteError::Refused("promotion_unproven"));
    };
    let (Some(assignment), Some(child_generation)) = (record.assignment, record.child_generation)
    else {
        return Err(PromoteError::Refused("no_consume"));
    };
    if record.generation.checked_add(1) != Some(child_generation) {
        return Err(PromoteError::Refused("no_consume"));
    }
    Ok(PromotionReceipt {
        operation: checks.operation,
        assignment,
        dataset: record.dataset,
        parent_generation: record.generation,
        parent_activation: record.activation,
        slot: record.slot,
        target_incarnation: record.volume_incarnation,
        system_identifier: after.system_identifier,
        parent_timeline: checks.frozen.parent_timeline,
        child_timeline,
        fork_lsn,
    })
}

/// A rerun: the stored receipt must still describe this cluster.
async fn readback(
    actor: &mut impl LocalActor,
    pgdata: Pgdata,
    checks: &Preconditions<'_>,
    stored: PromotionReceipt,
) -> Result<PromotionReceipt, PromoteError> {
    let status = actor.status(pgdata).await?;
    let expected = complete(checks, &status)?;
    if expected == stored {
        Ok(stored)
    } else {
        Err(PromoteError::Refused("receipt_mismatch"))
    }
}

#[cfg(test)]
#[path = "promote_actor_tests.rs"]
mod tests;
