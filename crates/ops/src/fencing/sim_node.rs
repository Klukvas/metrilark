//! Two simulated nodes behind one [`NodeChannel`] for the operator tests of
//! package C: each node answers only steps that name its own slot (as the
//! host binary does with `slot_not_on_this_node`), prints the host's done
//! line, its `cluster-status` and `host-record` answers, and counts what it
//! was asked. Not the host code: the host itself is tested in `host::`.
//!
//! Gaps (review of P3a-C, F1): this simulation does NOT enforce the node's
//! own rules, so a pass here proves nothing about them: the rejoin session
//! held by the operation; the record `consuming` for the operation;
//! `rejoin.closed == operation`; the writers, journal and control-plane
//! running checks; the slot-change lock; the `pg_controldata` readback; the
//! pgdata trust checks; and the `active` record the opening steps require.
//! Before S23c is wired, a loopback test must drive the real node code
//! (`host::run_step`) instead (`docs/plans/stage-4/decisions.md`, 4-08
//! P3a-C).

use std::sync::{Arc, Mutex};

use serde_json::json;
use uuid::Uuid;

use super::node::{NodeChannel, NodeError, NodeStep};
use super::node_step::{ClusterAnswer, RecordAnswer};
use crate::restore::core::host_record::{HostRecord, Slot};
use crate::restore::core::promote_actor::Pgdata;

pub const SYSTEM_IDENTIFIER: u64 = 7_300_000_000_000_000_001;

/// One simulated node.
#[derive(Clone, Debug)]
pub struct SimNode {
    pub reachable: bool,
    pub record: Option<HostRecord>,
    pub in_recovery: bool,
    /// The answer every step gets instead of its own, when set.
    pub refuse: Option<NodeError>,
    /// Answer this text to `cluster-status` instead of the real one.
    pub status_override: Option<String>,
}

impl SimNode {
    pub fn standby(record: Option<HostRecord>) -> Self {
        Self {
            reachable: true,
            record,
            in_recovery: true,
            refuse: None,
            status_override: None,
        }
    }
}

#[derive(Debug)]
pub struct Fleet {
    pub nodes: [SimNode; 2],
    /// Every step asked, with the node it was sent to and its operation.
    pub asked: Vec<(Slot, NodeStep, Uuid)>,
}

/// The shared channel; clones see one fleet.
#[derive(Clone, Debug)]
pub struct SimNodes(pub Arc<Mutex<Fleet>>);

impl SimNodes {
    pub fn new(a: SimNode, b: SimNode) -> Self {
        Self(Arc::new(Mutex::new(Fleet {
            nodes: [a, b],
            asked: Vec::new(),
        })))
    }

    pub fn asked(&self) -> Vec<(Slot, NodeStep, Uuid)> {
        self.0.lock().expect("fleet").asked.clone()
    }

    pub fn count(&self, step: NodeStep) -> usize {
        self.asked()
            .iter()
            .filter(|(_, asked, _)| *asked == step)
            .count()
    }

    pub fn set(&self, slot: Slot, edit: impl FnOnce(&mut SimNode)) {
        edit(&mut self.0.lock().expect("fleet").nodes[index(slot)]);
    }
}

fn index(slot: Slot) -> usize {
    usize::from(slot == Slot::B)
}

fn named_slot(step: NodeStep) -> Option<Slot> {
    match step {
        NodeStep::CloseServices(slot)
        | NodeStep::StopWriters(slot)
        | NodeStep::Promote(slot)
        | NodeStep::ClusterStatus(slot)
        | NodeStep::HostRecord(slot)
        | NodeStep::Wipe(slot)
        | NodeStep::RejoinSession(slot) => Some(slot),
        NodeStep::Basebackup { slot, .. } => Some(slot),
        _ => None,
    }
}

fn done(slot: Slot, step: NodeStep, operation: Uuid) -> String {
    json!({"step": step.name(), "slot": slot.as_str(), "operation": operation, "done": true})
        .to_string()
}

impl NodeChannel for SimNodes {
    async fn run(
        &mut self,
        node: Slot,
        step: NodeStep,
        operation: Uuid,
    ) -> Result<String, NodeError> {
        let mut fleet = self.0.lock().expect("fleet");
        fleet.asked.push((node, step, operation));
        let state = &mut fleet.nodes[index(node)];
        if !state.reachable {
            return Err(NodeError::Unreachable("node_unreachable"));
        }
        if let Some(error) = state.refuse {
            return Err(error);
        }
        if named_slot(step).is_some_and(|slot| slot != node) {
            return Err(NodeError::Refused("node_step_refused"));
        }
        Ok(match step {
            NodeStep::WriterSessions => "0".to_owned(),
            NodeStep::ClusterStatus(slot) => match &state.status_override {
                Some(text) => text.clone(),
                None => serde_json::to_string(&ClusterAnswer {
                    step: "cluster-status".into(),
                    slot: slot.as_str().into(),
                    operation,
                    peer_service: Pgdata::of(slot).service().into(),
                    system_identifier: SYSTEM_IDENTIFIER,
                    in_recovery: state.in_recovery,
                    timeline: if state.in_recovery { 1 } else { 2 },
                    fork_lsn: (!state.in_recovery).then(|| "0/3000060".into()),
                    control_plane_in_recovery: state.in_recovery,
                })
                .expect("status"),
            },
            NodeStep::HostRecord(slot) => serde_json::to_string(&RecordAnswer {
                step: "host-record".into(),
                slot: slot.as_str().into(),
                operation,
                record: state
                    .record
                    .as_ref()
                    .map(|record| String::from_utf8(record.encode()).expect("utf-8")),
            })
            .expect("record"),
            NodeStep::Promote(_) => {
                // Status first and idempotent (D8).
                state.in_recovery = false;
                done(node, step, operation)
            }
            _ => done(node, step, operation),
        })
    }
}
