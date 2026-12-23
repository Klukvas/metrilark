//! The node-aware adapter on fake transports: where each role runs, before
//! and after a promote.
use super::{ActiveSlot, NodeAwareActor, RemoteActor, SlotFuture, slot_of};
use crate::journal_lifecycle::actor::{ActorFuture, ActorOutput, Node, ReadbackActor};
use crate::journal_readback::{ActorPhase, NodeSlot};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

/// The journal's `active_slot`, switched by a promote.
struct Journal(Mutex<NodeSlot>);

impl ActiveSlot for Journal {
    fn active_slot(&self) -> SlotFuture<'_> {
        let slot = *self.0.lock().expect("active slot");
        Box::pin(async move { Ok(slot) })
    }
}

type Calls = Arc<Mutex<Vec<(&'static str, Option<NodeSlot>, Node)>>>;

/// Records where a phase ran: `here` (local) or `peer` with the slot.
struct Recorder {
    calls: Calls,
}

impl ReadbackActor for Recorder {
    fn run(&self, node: Node, _: Uuid, _: ActorPhase, _: Duration) -> ActorFuture<'_> {
        self.calls.lock().expect("calls").push(("here", None, node));
        Box::pin(async {
            Ok(ActorOutput {
                exit_code: 0,
                stdout: Vec::new(),
            })
        })
    }
}

impl RemoteActor for Recorder {
    fn run_on(&self, slot: NodeSlot, _: Uuid, phase: ActorPhase, _: Duration) -> ActorFuture<'_> {
        let node = if phase == ActorPhase::Standby {
            Node::Standby
        } else {
            Node::Primary
        };
        self.calls
            .lock()
            .expect("calls")
            .push(("peer", Some(slot), node));
        Box::pin(async { Err(super::super::closure::STANDBY_ON_PEER) })
    }
}

fn adapter(local: NodeSlot, journal: Arc<Journal>, calls: &Calls) -> NodeAwareActor {
    let recorder = Arc::new(Recorder {
        calls: calls.clone(),
    });
    NodeAwareActor::new(vec![local], journal, recorder.clone(), recorder)
}

async fn run(actor: &NodeAwareActor, node: Node, phase: ActorPhase) -> Result<i32, &'static str> {
    actor
        .run(node, Uuid::nil(), phase, Duration::from_secs(1))
        .await
        .map(|output| output.exit_code)
}

#[test]
fn roles_map_to_slots_through_the_active_slot() {
    assert_eq!(slot_of(Node::Primary, NodeSlot::A), NodeSlot::A);
    assert_eq!(slot_of(Node::Standby, NodeSlot::A), NodeSlot::B);
    assert_eq!(slot_of(Node::Primary, NodeSlot::B), NodeSlot::B);
    assert_eq!(slot_of(Node::Standby, NodeSlot::B), NodeSlot::A);
}

/// Slot a is primary: its host runs the primary phases itself and hands the
/// standby phase to slot b's host. After the promote of b nothing restarts:
/// the same adapter on b's host now runs the primary phases locally.
#[tokio::test]
async fn standby_actor_switches_on_promote() {
    let journal = Arc::new(Journal(Mutex::new(NodeSlot::A)));
    let calls: Calls = Arc::default();
    let on_a = adapter(NodeSlot::A, journal.clone(), &calls);
    let on_b = adapter(NodeSlot::B, journal.clone(), &calls);

    assert_eq!(run(&on_a, Node::Primary, ActorPhase::Primary).await, Ok(0));
    assert_eq!(
        run(&on_a, Node::Standby, ActorPhase::Standby).await,
        Err("standby_on_peer")
    );
    assert_eq!(run(&on_b, Node::Standby, ActorPhase::Standby).await, Ok(0));

    *journal.0.lock().expect("promote") = NodeSlot::B;
    assert_eq!(run(&on_b, Node::Primary, ActorPhase::Primary).await, Ok(0));
    assert_eq!(
        run(&on_b, Node::Standby, ActorPhase::Standby).await,
        Err("standby_on_peer")
    );

    let calls = calls.lock().expect("calls").clone();
    assert_eq!(
        calls,
        [
            ("here", None, Node::Primary),
            ("peer", Some(NodeSlot::B), Node::Standby),
            ("here", None, Node::Standby),
            ("here", None, Node::Primary),
            ("peer", Some(NodeSlot::A), Node::Standby),
        ]
    );
}

/// A host carrying both slots (the stand) runs every phase itself; an
/// unreadable active slot is an actor error the round retries (Q2).
#[tokio::test]
async fn a_host_with_both_slots_runs_every_phase_and_an_unknown_role_fails() {
    struct Unreadable;
    impl ActiveSlot for Unreadable {
        fn active_slot(&self) -> SlotFuture<'_> {
            Box::pin(async { Err("actor_unavailable") })
        }
    }
    let calls: Calls = Arc::default();
    let recorder = Arc::new(Recorder {
        calls: calls.clone(),
    });
    let journal = Arc::new(Journal(Mutex::new(NodeSlot::B)));
    let both = NodeAwareActor::new(
        vec![NodeSlot::A, NodeSlot::B],
        journal,
        recorder.clone(),
        recorder.clone(),
    );
    assert_eq!(run(&both, Node::Primary, ActorPhase::Primary).await, Ok(0));
    assert_eq!(run(&both, Node::Standby, ActorPhase::Standby).await, Ok(0));
    let blind = NodeAwareActor::new(
        vec![NodeSlot::A],
        Arc::new(Unreadable),
        recorder.clone(),
        recorder,
    );
    assert_eq!(
        run(&blind, Node::Standby, ActorPhase::Standby).await,
        Err("actor_unavailable")
    );
    assert!(
        calls
            .lock()
            .expect("calls")
            .iter()
            .all(|call| call.0 == "here")
    );
}

/// 4-07 S19b: the roles of a host follow the journal. Slot a's host is the
/// primary role and slot b's the standby role; after the promote of b they
/// swap, and a host with both slots plays both.
#[tokio::test]
async fn roles_here_follow_the_active_slot() {
    let journal = Arc::new(Journal(Mutex::new(NodeSlot::A)));
    let calls = Calls::default();
    let host_a = adapter(NodeSlot::A, journal.clone(), &calls);
    let host_b = adapter(NodeSlot::B, journal.clone(), &calls);
    assert_eq!(roles(&host_a).await, (Ok(true), Ok(false)));
    assert_eq!(roles(&host_b).await, (Ok(false), Ok(true)));
    *journal.0.lock().expect("promote") = NodeSlot::B;
    assert_eq!(roles(&host_a).await, (Ok(false), Ok(true)));
    assert_eq!(roles(&host_b).await, (Ok(true), Ok(false)));
    let recorder = Arc::new(Recorder {
        calls: calls.clone(),
    });
    let both = NodeAwareActor::new(
        vec![NodeSlot::A, NodeSlot::B],
        journal,
        recorder.clone(),
        recorder,
    );
    assert_eq!(roles(&both).await, (Ok(true), Ok(true)));
    assert!(calls.lock().expect("calls").is_empty(), "no phase ran");
}

type Here = Result<bool, &'static str>;

async fn roles(actor: &NodeAwareActor) -> (Here, Here) {
    (
        actor.runs_here(Node::Primary).await,
        actor.runs_here(Node::Standby).await,
    )
}
