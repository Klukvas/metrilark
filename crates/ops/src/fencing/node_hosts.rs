//! The node side of `metrilark failover run` ([`crate::failover::Hosts`],
//! 4-08 P3a package C): the candidate's node over [`NodePorts`], the
//! provider fence, and the local promote actor ([`NodeActor`]).
//!
//! * `close`: `close-services` with the candidate's own slot on the
//!   candidate (required), then on the old writer's node, which may only be
//!   unreachable — never refused or "retry".
//! * `fence`: decision D7, [`fence_slot`] with the old writer's slot and
//!   activation from the journal `Meta` on the candidate, the candidate
//!   kept; the candidate must be the designated target.
//! * `promote`: a rejoin session of THIS operation on the candidate held
//!   for the whole step, the frozen identity from `cluster-status` before
//!   anything changes, then [`promote_behind_fence`]: consume through the
//!   session, drain through [`NodeWriters`], promote through the actor.
//! * `open_ingest`, `start_salt_rotator`, `open_api`: one step on the
//!   candidate, success only on its done line naming that step, the
//!   candidate's slot and this operation.
//!
//! The candidate is the journal `Meta.designated_target`, and only if its
//! own node's `host-record` is the registered (`eligible`) or this
//! operation's `consuming` record; the old writer's node is not asked. A
//! dry run first needs both nodes to declare development or test
//! themselves ([`NodePorts::declared_environment`]). Every refusal keeps
//! the state machine's verdicts: a [`Stopped`] code becomes the step's
//! [`PortError`], nothing is taken as success and no retry advances the run.

use std::future::Future;
use std::path::PathBuf;

use uuid::Uuid;

use super::actor::NodeActor;
use super::hosts::{Behind, promote_behind_fence};
use super::node::{NodeChannel, NodeError, NodeStep, NodeWriters, completed, stopped};
use super::node_step::RecordAnswer;
use super::provider::{Fenced, ProviderFence, fence_slot};
use super::{Deadlines, Stopped};
use crate::failover::{FailureEvidence, PortError, Promoted};
use crate::restore::core::allocator::{JournalPrimary, Meta};
use crate::restore::core::host_record::{HostRecord, HostRecords, Slot, State};
use crate::restore::core::promote_actor::{
    FenceReceipt, FrozenCandidate, LocalActor, Pgdata, PromotionReceipt,
};

/// What the hosts reach the nodes and the candidate's journal through.
pub trait NodePorts: Send {
    type Channel: NodeChannel + Clone + Send + Sync;
    type Records: HostRecords + Send;
    type Primary: JournalPrimary + Send;
    /// Both nodes' keys are pinned and the operator key is safe; no network.
    fn check(&self) -> Result<(), &'static str>;
    fn channel(&self) -> Self::Channel;
    /// The rejoin session on `slot`'s node, for `operation`.
    fn records(
        &mut self,
        slot: Slot,
        operation: Uuid,
    ) -> impl Future<Output = Result<Self::Records, Stopped>> + Send;
    /// The journal on `slot`'s node as the `failover` login.
    fn primary(
        &mut self,
        slot: Slot,
    ) -> impl Future<Output = Result<Self::Primary, Stopped>> + Send;
    /// The journal's `Meta` through the run's own journal login (no node).
    fn meta(&mut self) -> impl Future<Output = Result<Meta, Stopped>> + Send;
    /// The environment `slot`'s node declares about itself, `None` when it
    /// declares none.
    fn declared_environment(
        &mut self,
        slot: Slot,
    ) -> impl Future<Output = Result<Option<String>, Stopped>> + Send;
}

/// The environments whose nodes a dry run may change: it fences nothing, so
/// any other node could be promoted while its old writer still serves.
const DISPOSABLE: [&str; 2] = ["development", "test"];

/// One failover run's hosts.
#[derive(Debug)]
pub struct NodeHosts<N, P> {
    ports: N,
    provider: P,
    operation: Uuid,
    state_dir: PathBuf,
    deadlines: Deadlines,
    /// Only the dry-run provider may answer the failure question here.
    dry_run: bool,
    /// A dry run's proof that both nodes declared a disposable environment.
    disposable: bool,
    candidate: Option<Slot>,
}

impl<N: NodePorts, P: ProviderFence + Send> NodeHosts<N, P> {
    pub fn new(ports: N, provider: P, operation: Uuid, state_dir: PathBuf, dry_run: bool) -> Self {
        Self {
            ports,
            provider,
            operation,
            state_dir,
            deadlines: Deadlines::PRODUCTION,
            dry_run,
            disposable: false,
            candidate: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_deadlines(mut self, deadlines: Deadlines) -> Self {
        self.deadlines = deadlines;
        self
    }

    /// A dry run changes a node only after BOTH nodes declared development
    /// or test themselves; the operator's own `METRILARK__ENV` proves
    /// nothing about where its ssh lands. Checked once, before the first
    /// step any node is sent.
    async fn require_disposable_nodes(&mut self) -> Result<(), PortError> {
        if !self.dry_run || self.disposable {
            return Ok(());
        }
        for slot in [Slot::A, Slot::B] {
            let declared = self.ports.declared_environment(slot).await.map_err(stop)?;
            if !declared.is_some_and(|env| DISPOSABLE.contains(&env.as_str())) {
                return Err(PortError("node_environment_undeclared"));
            }
        }
        self.disposable = true;
        Ok(())
    }

    /// The journal's designated target, if its own node holds the
    /// registered (`eligible`) record or this operation's `consuming` one;
    /// read once. The old writer's node is never asked: whatever it answers
    /// or fails with does not choose the candidate.
    async fn candidate(&mut self) -> Result<Slot, PortError> {
        self.require_disposable_nodes().await?;
        if let Some(slot) = self.candidate {
            return Ok(slot);
        }
        let meta = self.ports.meta().await.map_err(stop)?;
        let slot = meta
            .designated_target
            .filter(|slot| *slot != meta.active_slot)
            .ok_or(PortError("failover_candidate_unknown"))?;
        let record = host_record(&mut self.ports.channel(), slot, self.operation)
            .await
            .map_err(|error| PortError(stopped(error).code()))?;
        if !record.is_some_and(|record| self.is_candidate(&record)) {
            return Err(PortError("failover_candidate_unknown"));
        }
        self.candidate = Some(slot);
        Ok(slot)
    }

    fn is_candidate(&self, record: &HostRecord) -> bool {
        match record.state {
            State::Eligible => true,
            State::Consuming => record.operation == Some(self.operation),
            State::Active | State::Retired => false,
        }
    }

    /// One step on the candidate; only its done line is success.
    async fn on_candidate(&mut self, step: impl Fn(Slot) -> NodeStep) -> Result<(), PortError> {
        let slot = self.candidate().await?;
        let step = step(slot);
        let answer = self
            .ports
            .channel()
            .run(slot, step, self.operation)
            .await
            .map_err(|error| PortError(stopped(error).code()))?;
        if completed(&answer, step, slot, self.operation) {
            Ok(())
        } else {
            Err(PortError("node_step_unconfirmed"))
        }
    }

    async fn promote_on(
        &mut self,
        slot: Slot,
        fence: &FenceReceipt,
    ) -> Result<(PromotionReceipt, bool), PortError> {
        let records = self
            .ports
            .records(slot, self.operation)
            .await
            .map_err(stop)?;
        let mut primary = self.ports.primary(slot).await.map_err(stop)?;
        let mut actor = NodeActor::new(self.ports.channel(), slot, self.operation, &self.state_dir)
            .map_err(port)?;
        let frozen = frozen(&mut actor, slot, self.operation).await?;
        let mut writers = NodeWriters::new(
            self.ports.channel(),
            &mut self.provider,
            fence,
            self.operation,
            self.deadlines,
        );
        let plan = Behind {
            operation: self.operation,
            record: &records,
            fence,
            frozen: &frozen,
            deadlines: self.deadlines,
        };
        let receipt = promote_behind_fence(&mut primary, &mut writers, &mut actor, &plan)
            .await
            .map_err(stop)?;
        // The control-pg's state after the promotion, read again.
        actor.status(Pgdata::of(slot)).await.map_err(port)?;
        let control_plane_in_recovery = actor
            .control_plane_in_recovery()
            .ok_or(PortError("cluster_status_unreadable"))?;
        drop(records);
        Ok((receipt, control_plane_in_recovery))
    }
}

/// The candidate's identity before anything changes it: from
/// `cluster-status` while it is still a standby, or from this operation's
/// receipt on a rerun after the promotion.
async fn frozen(
    actor: &mut impl LocalActor,
    slot: Slot,
    operation: Uuid,
) -> Result<FrozenCandidate, PortError> {
    if let Some(receipt) = actor.receipt(operation).await.map_err(port)? {
        return Ok(FrozenCandidate {
            system_identifier: receipt.system_identifier,
            parent_timeline: receipt.parent_timeline,
        });
    }
    let status = actor.status(Pgdata::of(slot)).await.map_err(port)?;
    if !status.in_recovery {
        // Promoted without a receipt (D8): never inferred.
        return Err(PortError("already_promoted"));
    }
    Ok(FrozenCandidate {
        system_identifier: status.system_identifier,
        parent_timeline: status.timeline,
    })
}

/// The record `slot`'s node holds, as its `host-record` step prints it.
async fn host_record(
    channel: &mut impl NodeChannel,
    slot: Slot,
    operation: Uuid,
) -> Result<Option<HostRecord>, NodeError> {
    let unreadable = NodeError::Refused("host_record_answer_unreadable");
    let answer = channel
        .run(slot, NodeStep::HostRecord(slot), operation)
        .await?;
    let record: RecordAnswer = serde_json::from_str(&answer).map_err(|_| unreadable)?;
    if record.step != "host-record" || record.slot != slot.as_str() || record.operation != operation
    {
        return Err(unreadable);
    }
    match record.record {
        None => Ok(None),
        Some(text) => {
            let record = HostRecord::decode(text.as_bytes()).map_err(|_| unreadable)?;
            if record.slot == slot {
                Ok(Some(record))
            } else {
                Err(unreadable)
            }
        }
    }
}

/// What a rejoin of `slot` takes from the active writer's record on the
/// other node (`host-record`): the LSN its activation was registered at and
/// the dataset's e1 receipt digest. Only an `active` record of the other
/// slot counts.
pub async fn active_writer_facts(
    channel: &mut impl NodeChannel,
    slot: Slot,
    operation: Uuid,
) -> Result<(u64, String), Stopped> {
    let active = other(slot);
    let record = host_record(channel, active, operation)
        .await
        .map_err(stopped)?
        .filter(|record| record.state == State::Active)
        .ok_or(Stopped::Closed("active_writer_record_missing"))?;
    let lsn = record
        .registered_lsn
        .as_deref()
        .and_then(crate::restore::core::host_record::parse_lsn)
        .ok_or(Stopped::Closed("activation_lsn_unknown"))?;
    Ok((lsn, record.receipt_sha256))
}

fn stop(stopped: Stopped) -> PortError {
    PortError(stopped.code())
}

fn port(error: crate::restore::core::promote_actor::PromoteError) -> PortError {
    stop(error.into())
}

impl Stopped {
    /// The static code of a stop, whatever its kind.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Retry(code) | Self::Closed(code) => code,
            Self::Seed(_) => "seed_step_stopped",
        }
    }
}

impl<N: NodePorts, P: ProviderFence + Send> crate::failover::Hosts for NodeHosts<N, P> {
    fn ready(&self) -> Result<(), PortError> {
        self.ports.check().map_err(PortError)
    }

    /// The external heartbeat and the provider's status (O-12) have no
    /// adapter: only a dry run in development or test answers, and it
    /// answers what its own fence would.
    async fn failure(&mut self) -> Result<FailureEvidence, PortError> {
        if !self.dry_run {
            return Err(PortError("failure_evidence_adapter_missing"));
        }
        Ok(FailureEvidence {
            confirmed_externally: true,
            degradation_window_open: false,
        })
    }

    async fn close(&mut self) -> Result<(), PortError> {
        self.on_candidate(NodeStep::CloseServices).await?;
        let old = other(self.candidate().await?);
        let step = NodeStep::CloseServices(old);
        match self.ports.channel().run(old, step, self.operation).await {
            Ok(answer) if completed(&answer, step, old, self.operation) => Ok(()),
            Ok(_) => Err(PortError("node_step_unconfirmed")),
            // The old writer may be dead; its fence comes next.
            Err(NodeError::Unreachable(_)) => Ok(()),
            Err(error) => Err(PortError(stopped(error).code())),
        }
    }

    async fn fence(&mut self, operation: Uuid) -> Result<FenceReceipt, PortError> {
        if operation != self.operation {
            return Err(PortError("fence_operation_mismatch"));
        }
        let candidate = self.candidate().await?;
        let meta = self
            .ports
            .primary(candidate)
            .await
            .map_err(stop)?
            .meta()
            .await
            .map_err(|error| stop(error.into()))?;
        if meta.designated_target != Some(candidate) || meta.active_slot == candidate {
            return Err(PortError("candidate_not_designated"));
        }
        let writer = Fenced {
            slot: meta.active_slot,
            activation: meta.activation,
        };
        fence_slot(
            &mut self.provider,
            writer,
            candidate,
            operation,
            None,
            &self.deadlines,
        )
        .await
        .map_err(stop)
    }

    async fn promote(
        &mut self,
        operation: Uuid,
        fence: &FenceReceipt,
    ) -> Result<Promoted, PortError> {
        if operation != self.operation || fence.operation != operation {
            return Err(PortError("promote_operation_mismatch"));
        }
        let candidate = self.candidate().await?;
        if fence.fenced_slot == candidate {
            return Err(PortError("fence_target_is_kept"));
        }
        let (journal, control_plane_in_recovery) = self.promote_on(candidate, fence).await?;
        Ok(Promoted {
            journal,
            control_plane_in_recovery,
        })
    }

    /// Step 10 runs the local `api` binary; the CLI owns it.
    async fn billing_reconcile(
        &mut self,
        _since: chrono::DateTime<chrono::Utc>,
    ) -> Result<i32, PortError> {
        Err(PortError("billing_reconcile_not_a_node_step"))
    }

    async fn open_ingest(&mut self) -> Result<(), PortError> {
        self.on_candidate(|_| NodeStep::OpenIngest).await
    }

    async fn start_salt_rotator(&mut self) -> Result<(), PortError> {
        self.on_candidate(|_| NodeStep::StartSaltRotator).await
    }

    async fn open_api(&mut self) -> Result<(), PortError> {
        self.on_candidate(|_| NodeStep::OpenApi).await
    }
}

fn other(slot: Slot) -> Slot {
    match slot {
        Slot::A => Slot::B,
        Slot::B => Slot::A,
    }
}

#[cfg(test)]
#[path = "node_hosts_tests.rs"]
mod tests;
