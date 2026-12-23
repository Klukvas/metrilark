//! The node-aware actor adapter (2-28 → 4-07 S19). A lifecycle phase names
//! a role — the primary or the standby — and the role maps to a journal
//! slot only through the journal's current `active_slot`, read again on
//! every call: after a promote the same phase lands on the other slot
//! without a restart. A slot hosted here runs the fixed local actor; any
//! other slot goes to the [`RemoteActor`] of the deployment (S19b: the
//! standby's own worker runs its phase, so the primary's worker answers
//! `standby_on_peer` and the round waits for it).
//!
//! The slot paths and service accounts are the promote actor's (4-07 S14):
//! `crates/ops` checks both tables are the same.
use super::actor::{ActorFuture, HereFuture, Node, ReadbackActor};
use super::sql;
use crate::journal_readback::{ActorPhase, NodeSlot};
use sqlx::PgPool;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// The registered PGDATA of a slot on the journal LV `/srv/journal` (4-09).
pub const fn slot_pgdata(slot: NodeSlot) -> &'static str {
    match slot {
        NodeSlot::A => "/srv/journal/slot_a/pgdata",
        NodeSlot::B => "/srv/journal/slot_b/pgdata",
    }
}

/// The OS account owning a slot's PGDATA, under which its actor runs.
pub const fn slot_service(slot: NodeSlot) -> &'static str {
    match slot {
        NodeSlot::A => "metrilark-journal-a",
        NodeSlot::B => "metrilark-journal-b",
    }
}

pub const fn other_slot(slot: NodeSlot) -> NodeSlot {
    match slot {
        NodeSlot::A => NodeSlot::B,
        NodeSlot::B => NodeSlot::A,
    }
}

pub type SlotFuture<'a> = Pin<Box<dyn Future<Output = Result<NodeSlot, &'static str>> + Send + 'a>>;

/// The journal's current `active_slot` (the primary's slot).
pub trait ActiveSlot: Send + Sync {
    fn active_slot(&self) -> SlotFuture<'_>;
}

/// `journal_meta.active_slot` of the primary, under `journal_maint`.
#[derive(Clone, Debug)]
pub struct JournalActiveSlot(pub PgPool);

impl ActiveSlot for JournalActiveSlot {
    fn active_slot(&self) -> SlotFuture<'_> {
        Box::pin(async move {
            let slot = sql::active_slot(&self.0)
                .await
                .map_err(|_| "active_slot_unavailable")?;
            NodeSlot::parse(&slot).ok_or("active_slot_unknown")
        })
    }
}

/// The standby's own worker runs its phase (4-07 S19b, decision B): from
/// any other host the phase is left to it, and the round waits (Q2).
#[derive(Clone, Copy, Debug, Default)]
pub struct PeerWorker;

impl RemoteActor for PeerWorker {
    fn run_on(&self, _: NodeSlot, _: Uuid, _: ActorPhase, _: Duration) -> ActorFuture<'_> {
        Box::pin(async { Err(super::closure::STANDBY_ON_PEER) })
    }
}

/// Runs a phase on a slot this host does not carry.
pub trait RemoteActor: Send + Sync {
    fn run_on(
        &self,
        slot: NodeSlot,
        operation_id: Uuid,
        phase: ActorPhase,
        timeout: Duration,
    ) -> ActorFuture<'_>;
}

/// The slot a role is on, given the active slot.
pub const fn slot_of(node: Node, active: NodeSlot) -> NodeSlot {
    match node {
        Node::Primary => active,
        Node::Standby => other_slot(active),
    }
}

pub struct NodeAwareActor {
    local_slots: Vec<NodeSlot>,
    active: Arc<dyn ActiveSlot>,
    local: Arc<dyn ReadbackActor>,
    remote: Arc<dyn RemoteActor>,
}

impl std::fmt::Debug for NodeAwareActor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NodeAwareActor")
            .field("local_slots", &self.local_slots)
            .finish_non_exhaustive()
    }
}

impl NodeAwareActor {
    /// `local_slots`: the slots whose PGDATA this host carries.
    pub fn new(
        local_slots: Vec<NodeSlot>,
        active: Arc<dyn ActiveSlot>,
        local: Arc<dyn ReadbackActor>,
        remote: Arc<dyn RemoteActor>,
    ) -> Self {
        Self {
            local_slots,
            active,
            local,
            remote,
        }
    }
}

impl ReadbackActor for NodeAwareActor {
    fn run(
        &self,
        node: Node,
        operation_id: Uuid,
        phase: ActorPhase,
        timeout: Duration,
    ) -> ActorFuture<'_> {
        Box::pin(async move {
            let active = tokio::time::timeout(timeout, self.active.active_slot())
                .await
                .map_err(|_| "actor_timeout")??;
            let slot = slot_of(node, active);
            if self.local_slots.contains(&slot) {
                self.local
                    .run_slot(slot, node, operation_id, phase, timeout)
                    .await
            } else {
                self.remote.run_on(slot, operation_id, phase, timeout).await
            }
        })
    }

    fn runs_here(&self, node: Node) -> HereFuture<'_> {
        Box::pin(async move {
            let active = self.active.active_slot().await?;
            Ok(self.local_slots.contains(&slot_of(node, active)))
        })
    }
}

#[cfg(test)]
#[path = "node_actor_tests.rs"]
mod tests;
