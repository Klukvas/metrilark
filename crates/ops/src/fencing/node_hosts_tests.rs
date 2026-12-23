//! `NodeHosts` over two simulated nodes, the dry-run provider and the fake
//! journal: the candidate is found by its record, every step names the
//! addressed node's own slot, and a rerun never promotes twice.

use std::sync::{Arc, Mutex};

use uuid::Uuid;

use super::super::Stopped;
use super::super::dry_run::DryRunProvider;
use super::super::fake::{DEADLINES, Journal, Log, Scratch, candidate, id, meta, writer};
use super::super::node::{NodeError, NodeStep};
use super::super::sim_node::{SimNode, SimNodes};
use super::{NodeHosts, NodePorts};
use crate::failover::{Hosts, PortError};
use crate::restore::core::allocator::Meta;
use crate::restore::core::host_record::{HostRecord, RecordLock, Slot, State};

const OPERATION: Uuid = Uuid::from_u128(0x50);

struct Ports {
    nodes: SimNodes,
    scratch: Arc<Scratch>,
    meta: Arc<Mutex<Meta>>,
    log: Log,
    pinned: Result<(), &'static str>,
    /// What each node declares about itself (slot a, slot b).
    environments: [Option<&'static str>; 2],
}

impl NodePorts for Ports {
    type Channel = SimNodes;
    type Records = RecordLock;
    type Primary = Journal;

    fn check(&self) -> Result<(), &'static str> {
        self.pinned
    }
    fn channel(&self) -> SimNodes {
        self.nodes.clone()
    }
    async fn records(&mut self, slot: Slot, _operation: Uuid) -> Result<RecordLock, Stopped> {
        self.log.push("session");
        Ok(self.scratch.store(slot.as_str()).lock()?)
    }
    async fn primary(&mut self, _slot: Slot) -> Result<Journal, Stopped> {
        Ok(Journal {
            log: self.log.clone(),
            meta: self.meta.clone(),
            sampler: Arc::new(Mutex::new(false)),
            reserve_refusal: None,
        })
    }
    async fn meta(&mut self) -> Result<Meta, Stopped> {
        Ok(self.meta.lock().expect("meta").clone())
    }
    async fn declared_environment(&mut self, slot: Slot) -> Result<Option<String>, Stopped> {
        let declared = match slot {
            Slot::A => self.environments[0],
            Slot::B => self.environments[1],
        };
        Ok(declared.map(str::to_owned))
    }
}

/// Slot a, the old writer, is dead; slot b is the registered candidate.
fn hosts(label: &str) -> (NodeHosts<Ports, DryRunProvider>, SimNodes, Arc<Scratch>) {
    let scratch = Arc::new(Scratch::new(label));
    let store = scratch.store(Slot::B.as_str()).lock().expect("lock");
    store.replace(&candidate()).expect("eligible candidate");
    drop(store);
    let mut old = SimNode::standby(Some(writer(Slot::A, 10)));
    old.reachable = false;
    let nodes = SimNodes::new(old, SimNode::standby(Some(candidate())));
    let provider = DryRunProvider::open(&scratch.0, Some("test")).expect("provider");
    let ports = Ports {
        nodes: nodes.clone(),
        scratch: scratch.clone(),
        meta: Arc::new(Mutex::new(meta())),
        log: Log::default(),
        pinned: Ok(()),
        environments: [Some("test"), Some("development")],
    };
    let hosts = NodeHosts::new(ports, provider, OPERATION, scratch.0.clone(), true)
        .with_deadlines(DEADLINES);
    (hosts, nodes, scratch)
}

fn addressed_own_slot(nodes: &SimNodes) -> bool {
    nodes.asked().iter().all(|(node, step, operation)| {
        *operation == OPERATION
            && match step {
                NodeStep::CloseServices(slot)
                | NodeStep::StopWriters(slot)
                | NodeStep::Promote(slot)
                | NodeStep::ClusterStatus(slot)
                | NodeStep::HostRecord(slot) => slot == node,
                _ => true,
            }
    })
}

/// Acceptance of package C: consume, drain, promote, receipt written
/// once; the rerun reads back and sends no second `promote`.
#[tokio::test]
async fn hosts_close_fence_and_promote_the_candidate_once() {
    let (mut hosts, nodes, scratch) = hosts("node-hosts-promote");
    hosts.ready().expect("ready");
    assert!(hosts.failure().await.expect("dry run").confirmed_externally);
    hosts.close().await.expect("closed");
    let fence = hosts.fence(OPERATION).await.expect("fenced");
    assert_eq!(
        (fence.fenced_slot, fence.fenced_activation),
        (Slot::A, id(30))
    );
    let promoted = hosts.promote(OPERATION, &fence).await.expect("promoted");
    assert_eq!(promoted.journal.operation, OPERATION);
    assert_eq!(promoted.journal.slot, Slot::B);
    assert!(!promoted.control_plane_in_recovery);
    let again = hosts.promote(OPERATION, &fence).await.expect("read back");
    assert_eq!(again.journal, promoted.journal);
    assert_eq!(nodes.count(NodeStep::Promote(Slot::B)), 1);
    assert_eq!(nodes.count(NodeStep::Promote(Slot::A)), 0);
    assert_eq!(nodes.count(NodeStep::CloseServices(Slot::B)), 1);
    let receipt = scratch
        .0
        .join(super::super::actor::PROMOTIONS)
        .join(format!("{}.json", OPERATION.hyphenated()));
    assert!(receipt.is_file());
    let record = scratch.store(Slot::B.as_str()).lock().expect("lock");
    let state = record.read().expect("read").expect("record").state;
    assert_eq!(state, State::Consuming);
    drop(record);
    hosts.open_ingest().await.expect("ingest");
    hosts.start_salt_rotator().await.expect("salt rotator");
    hosts.open_api().await.expect("api");
    assert!(addressed_own_slot(&nodes));
    assert!(
        nodes
            .asked()
            .iter()
            .filter(|(_, step, _)| matches!(
                step,
                NodeStep::OpenIngest | NodeStep::StartSaltRotator | NodeStep::OpenApi
            ))
            .all(|(node, _, _)| *node == Slot::B)
    );
}

/// The old node may only be unreachable on close; any other answer stops.
#[tokio::test]
async fn close_tolerates_only_an_unreachable_old_node() {
    let (mut hosts, nodes, _scratch) = hosts("node-hosts-close");
    nodes.set(Slot::A, |node| {
        node.reachable = true;
        node.refuse = Some(NodeError::Retry("node_step_retry"));
    });
    assert_eq!(hosts.close().await, Err(PortError("node_step_retry")));
    nodes.set(Slot::A, |node| {
        node.refuse = Some(NodeError::Refused("node_step_refused"));
    });
    assert_eq!(hosts.close().await, Err(PortError("node_step_refused")));
}

/// F3: the candidate is the journal's designated target; whatever the old
/// writer's node would answer, it is never asked while finding it.
#[tokio::test]
async fn the_designated_candidate_is_found_whatever_the_old_node_does() {
    let old_answers = [
        None,
        Some(NodeError::Refused("node_step_refused")),
        Some(NodeError::Refused("node_host_key_changed")),
        Some(NodeError::Retry("node_step_retry")),
    ];
    for (round, answer) in old_answers.into_iter().enumerate() {
        let (mut hosts, nodes, _scratch) = hosts(&format!("node-hosts-old-{round}"));
        nodes.set(Slot::A, |node| {
            node.reachable = answer.is_some();
            node.refuse = answer;
        });
        assert_eq!(hosts.candidate().await, Ok(Slot::B), "{answer:?}");
        hosts.fence(OPERATION).await.expect("fenced");
        assert!(
            nodes.asked().iter().all(|(node, _, _)| *node == Slot::B),
            "{answer:?}: {:?}",
            nodes.asked()
        );
    }
}

/// F3: the designated node must hold the registered or this operation's
/// consuming record; nothing else makes a candidate and no step follows.
#[tokio::test]
async fn a_designated_node_without_an_eligible_record_is_no_candidate() {
    let consuming_elsewhere =
        crate::restore::core::host_record::consume(&candidate(), Uuid::from_u128(0x51))
            .expect("consuming for another operation");
    let records = [
        None,
        Some(writer(Slot::B, 12)),
        Some(HostRecord {
            state: State::Retired,
            ..candidate()
        }),
        Some(consuming_elsewhere),
    ];
    for (round, record) in records.into_iter().enumerate() {
        let (mut hosts, nodes, _scratch) = hosts(&format!("node-hosts-none-{round}"));
        nodes.set(Slot::B, |node| node.record = record);
        assert_eq!(
            hosts.close().await,
            Err(PortError("failover_candidate_unknown")),
            "round {round}"
        );
        assert_eq!(nodes.asked().len(), 1, "only the host-record of slot b");
        assert_eq!(nodes.count(NodeStep::HostRecord(Slot::B)), 1);
    }
    // No designated target, or the active slot itself: no node is asked.
    for target in [None, Some(Slot::A)] {
        let (mut hosts, nodes, _scratch) = hosts("node-hosts-undesignated");
        hosts.ports.meta.lock().expect("meta").designated_target = target;
        assert_eq!(
            hosts.close().await,
            Err(PortError("failover_candidate_unknown"))
        );
        assert!(nodes.asked().is_empty());
    }
}

/// F3: an unreachable designated node is a retry, and the other node is
/// not asked instead.
#[tokio::test]
async fn an_unreachable_designated_node_is_a_retry_and_nothing_else_is_asked() {
    let (mut hosts, nodes, _scratch) = hosts("node-hosts-candidate-down");
    nodes.set(Slot::A, |node| node.reachable = true);
    nodes.set(Slot::B, |node| node.reachable = false);
    assert_eq!(hosts.close().await, Err(PortError("node_unreachable")));
    assert_eq!(
        nodes.asked(),
        [(Slot::B, NodeStep::HostRecord(Slot::B), OPERATION)]
    );
}

/// F4: `close` on the candidate itself must succeed; an unreachable or a
/// "retry" candidate is never counted as closed and the old node is not
/// asked after it.
#[tokio::test]
async fn an_unreachable_or_retrying_candidate_stops_close() {
    let (mut hosts, nodes, _scratch) = hosts("node-hosts-close-candidate");
    assert_eq!(hosts.candidate().await, Ok(Slot::B));
    nodes.set(Slot::B, |node| node.reachable = false);
    assert_eq!(hosts.close().await, Err(PortError("node_unreachable")));
    nodes.set(Slot::B, |node| {
        node.reachable = true;
        node.refuse = Some(NodeError::Retry("node_step_retry"));
    });
    assert_eq!(hosts.close().await, Err(PortError("node_step_retry")));
    assert_eq!(nodes.count(NodeStep::CloseServices(Slot::A)), 0);
    nodes.set(Slot::B, |node| node.refuse = None);
    hosts
        .close()
        .await
        .expect("closed once the candidate answers");
}

/// F2b: a dry run sends no step to any node until BOTH nodes declared
/// development or test themselves; a node that declares nothing (a
/// production node has no such declaration) or anything else stops it.
#[tokio::test]
async fn a_dry_run_sends_nothing_until_both_nodes_declare_a_disposable_environment() {
    let (mut good, _nodes, _scratch) = hosts("node-hosts-env-good");
    let fence = good.fence(OPERATION).await.expect("fenced");
    let undeclared = Err(PortError("node_environment_undeclared"));
    for declared in [
        [None, Some("test")],
        [Some("test"), None],
        [Some("production"), Some("test")],
        [Some("test"), Some("staging")],
        [Some("test"), Some("staging-local")],
        [Some("TEST"), Some("test")],
    ] {
        let (mut hosts, nodes, _scratch) = hosts("node-hosts-env");
        hosts.ports.environments = declared;
        assert_eq!(hosts.close().await, undeclared, "{declared:?}");
        assert_eq!(
            hosts.fence(OPERATION).await.map(|_| ()),
            undeclared,
            "{declared:?}"
        );
        assert_eq!(
            hosts.promote(OPERATION, &fence).await.map(|_| ()),
            undeclared
        );
        assert_eq!(hosts.open_api().await, undeclared);
        assert!(nodes.asked().is_empty(), "{declared:?}");
    }
    // A run with a real provider does not depend on the declaration.
    let (dry, nodes, scratch) = hosts("node-hosts-env-real");
    let mut real = NodeHosts::new(dry.ports, dry.provider, OPERATION, scratch.0.clone(), false)
        .with_deadlines(DEADLINES);
    real.ports.environments = [None, None];
    real.close().await.expect("closed");
    assert_eq!(nodes.count(NodeStep::CloseServices(Slot::B)), 1);
}

/// The rejoin of slot b takes its facts from slot a's active record only,
/// asked with slot a's own slot.
#[tokio::test]
async fn rejoin_facts_come_from_the_active_writers_record() {
    let mut active = writer(Slot::A, 10);
    active.registered_lsn = Some("0/5000000".into());
    let mut nodes = SimNodes::new(
        SimNode::standby(Some(active.clone())),
        SimNode::standby(None),
    );
    let facts = super::active_writer_facts(&mut nodes, Slot::B, OPERATION).await;
    assert_eq!(facts, Ok((0x0500_0000, active.receipt_sha256.clone())));
    assert_eq!(
        nodes.asked(),
        [(Slot::A, NodeStep::HostRecord(Slot::A), OPERATION)]
    );
    let retired = crate::restore::core::host_record::HostRecord {
        state: State::Retired,
        ..active
    };
    nodes.set(Slot::A, |node| node.record = Some(retired));
    assert_eq!(
        super::active_writer_facts(&mut nodes, Slot::B, OPERATION).await,
        Err(Stopped::Closed("active_writer_record_missing"))
    );
    // A record of another slot at slot a's node is no answer at all.
    nodes.set(Slot::A, |node| node.record = Some(candidate()));
    assert_eq!(
        super::active_writer_facts(&mut nodes, Slot::B, OPERATION).await,
        Err(Stopped::Closed("host_record_answer_unreadable"))
    );
}

/// A real run without a failure adapter refuses the failure step, and a
/// fence for another operation is refused before the provider is asked.
#[tokio::test]
async fn failure_and_fence_refuse_what_they_cannot_prove() {
    let (hosts_dry, _nodes, scratch) = hosts("node-hosts-failure");
    let mut real = NodeHosts::new(
        hosts_dry.ports,
        hosts_dry.provider,
        OPERATION,
        scratch.0.clone(),
        false,
    );
    assert_eq!(
        real.failure().await,
        Err(PortError("failure_evidence_adapter_missing"))
    );
    assert_eq!(
        real.fence(Uuid::from_u128(0x51)).await,
        Err(PortError("fence_operation_mismatch"))
    );
}
