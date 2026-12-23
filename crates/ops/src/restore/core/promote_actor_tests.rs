//! The local actor against an owned fixture: a cluster that promotes when
//! told to, a receipt store that writes once, and a call log.

use super::{
    ClusterStatus, DrainReceipt, FenceReceipt, FrozenCandidate, LocalActor, Pgdata, Preconditions,
    PromoteError, PromotionReceipt, promote,
};
use crate::restore::core::host_record::{HostRecord, Slot, State};
use uuid::Uuid;

fn id(value: u128) -> Uuid {
    Uuid::from_u128(value)
}

const OPERATION: u128 = 50;
const SYSTEM: u64 = 7_400_000_000_000_000_001;

struct Fixture {
    status: ClusterStatus,
    /// What `pg_ctl promote` turns the cluster into.
    promoted: ClusterStatus,
    receipt: Option<PromotionReceipt>,
    promotes: Vec<&'static str>,
}

impl Fixture {
    fn standby() -> Self {
        let status = ClusterStatus {
            peer_service: "metrilark-journal-b".into(),
            system_identifier: SYSTEM,
            in_recovery: true,
            timeline: 3,
            fork_lsn: None,
        };
        let promoted = ClusterStatus {
            in_recovery: false,
            timeline: 4,
            fork_lsn: Some("0/5000098".into()),
            ..status.clone()
        };
        Self {
            status,
            promoted,
            receipt: None,
            promotes: Vec::new(),
        }
    }
}

impl LocalActor for Fixture {
    async fn status(&mut self, pgdata: Pgdata) -> Result<ClusterStatus, PromoteError> {
        assert_eq!(pgdata, Pgdata::of(Slot::B), "only the target's PGDATA");
        Ok(self.status.clone())
    }

    async fn promote(&mut self, pgdata: Pgdata) -> Result<(), PromoteError> {
        self.promotes.push(pgdata.path());
        self.status = self.promoted.clone();
        Ok(())
    }

    async fn receipt(&mut self, operation: Uuid) -> Result<Option<PromotionReceipt>, PromoteError> {
        Ok(self
            .receipt
            .clone()
            .filter(|stored| stored.operation == operation))
    }

    async fn write_receipt(&mut self, receipt: &PromotionReceipt) -> Result<(), PromoteError> {
        match &self.receipt {
            Some(stored) if stored != receipt => Err(PromoteError::Actor("receipt_exists")),
            _ => {
                self.receipt = Some(receipt.clone());
                Ok(())
            }
        }
    }
}

fn consuming() -> HostRecord {
    HostRecord {
        slot: Slot::B,
        dataset: id(1),
        volume_incarnation: id(4),
        state: State::Consuming,
        generation: 3,
        activation: id(30),
        child_generation: Some(4),
        assignment: Some(id(5)),
        operation: Some(id(OPERATION)),
        receipt_sha256: "cd".repeat(32),
        registered_lsn: Some("0/3000060".into()),
    }
}

const FENCE: FenceReceipt = FenceReceipt {
    operation: Uuid::from_u128(OPERATION),
    fenced_slot: Slot::A,
    fenced_activation: Uuid::from_u128(30),
};
const DRAIN: DrainReceipt = DrainReceipt {
    operation: Uuid::from_u128(OPERATION),
};
const FROZEN: FrozenCandidate = FrozenCandidate {
    system_identifier: SYSTEM,
    parent_timeline: 3,
};

fn checks(record: &HostRecord) -> Preconditions<'_> {
    Preconditions {
        record,
        operation: id(OPERATION),
        fence: Some(&FENCE),
        drain: Some(&DRAIN),
        frozen: &FROZEN,
    }
}

async fn refused(fixture: &mut Fixture, checks: Preconditions<'_>) -> &'static str {
    let error = promote(fixture, checks).await.expect_err("refused");
    assert!(fixture.promotes.is_empty(), "no pg_ctl on a refusal");
    error.code()
}

#[tokio::test]
async fn promote_local_actor_fixture_vectors() {
    let record = consuming();
    let mut fixture = Fixture::standby();
    let receipt = promote(&mut fixture, checks(&record))
        .await
        .expect("promote");
    assert_eq!(fixture.promotes, ["/srv/journal/slot_b/pgdata"]);
    assert_eq!(
        (
            receipt.parent_timeline,
            receipt.child_timeline,
            receipt.fork_lsn.as_str()
        ),
        (3, 4, "0/5000098")
    );
    assert_eq!(
        (
            receipt.parent_generation,
            receipt.parent_activation,
            receipt.assignment
        ),
        (3, id(30), id(5))
    );
    assert_eq!(fixture.receipt.as_ref(), Some(&receipt));
    // A rerun of the operation reads back only: no second promote.
    assert_eq!(promote(&mut fixture, checks(&record)).await, Ok(receipt));
    assert_eq!(fixture.promotes.len(), 1);
    assert_eq!(
        Pgdata::of(Slot::A).command(),
        ["pg_ctl", "promote", "-D", "/srv/journal/slot_a/pgdata"]
    );
}

#[tokio::test]
async fn promotion_refuses_without_consume_fence_or_drain() {
    let mut fixture = Fixture::standby();
    let eligible = HostRecord {
        state: State::Eligible,
        operation: None,
        child_generation: None,
        ..consuming()
    };
    assert_eq!(refused(&mut fixture, checks(&eligible)).await, "no_consume");
    let record = consuming();
    let other = Preconditions {
        operation: id(51),
        ..checks(&record)
    };
    assert_eq!(refused(&mut fixture, other).await, "no_consume");
    let unfenced = Preconditions {
        fence: None,
        ..checks(&record)
    };
    assert_eq!(refused(&mut fixture, unfenced).await, "no_fence");
    // A fence of the target itself, or of another writer, proves nothing.
    let self_fence = FenceReceipt {
        fenced_slot: Slot::B,
        ..FENCE
    };
    let wrong = Preconditions {
        fence: Some(&self_fence),
        ..checks(&record)
    };
    assert_eq!(refused(&mut fixture, wrong).await, "no_fence");
    let undrained = Preconditions {
        drain: None,
        ..checks(&record)
    };
    assert_eq!(refused(&mut fixture, undrained).await, "no_drain");
    let foreign_drain = DrainReceipt { operation: id(51) };
    let foreign = Preconditions {
        drain: Some(&foreign_drain),
        ..checks(&record)
    };
    assert_eq!(refused(&mut fixture, foreign).await, "no_drain");
}

#[tokio::test]
async fn promotion_refuses_a_wrong_cluster_or_a_second_promotion() {
    let record = consuming();
    // Another cluster in the registered PGDATA (wrong PGDATA or incarnation).
    let mut other = Fixture::standby();
    other.status.system_identifier = SYSTEM + 1;
    assert_eq!(refused(&mut other, checks(&record)).await, "wrong_pgdata");
    // The IPC peer is not the slot's service account.
    let mut peer = Fixture::standby();
    peer.status.peer_service = "postgres".into();
    assert_eq!(refused(&mut peer, checks(&record)).await, "wrong_peer");
    // Already out of recovery without a receipt of this operation.
    let mut promoted = Fixture::standby();
    promoted.status = promoted.promoted.clone();
    assert_eq!(
        refused(&mut promoted, checks(&record)).await,
        "already_promoted"
    );
}

#[tokio::test]
async fn an_unproven_or_drifted_promotion_is_closed() {
    let record = consuming();
    // pg_ctl returned, the cluster stayed in recovery.
    let mut stuck = Fixture::standby();
    stuck.promoted = stuck.status.clone();
    let error = promote(&mut stuck, checks(&record)).await;
    assert_eq!(error, Err(PromoteError::Refused("promotion_unproven")));
    assert!(stuck.receipt.is_none());
    // A stored receipt that no longer matches the cluster.
    let mut drifted = Fixture::standby();
    promote(&mut drifted, checks(&record))
        .await
        .expect("promote");
    drifted.status.timeline = 5;
    let error = promote(&mut drifted, checks(&record)).await;
    assert_eq!(error, Err(PromoteError::Refused("receipt_mismatch")));
    assert_eq!(drifted.promotes.len(), 1);
}

/// The node-aware readback adapter (4-07 S19) names the same PGDATA and
/// service accounts as the promote actor.
#[test]
fn the_readback_adapter_uses_the_promote_actor_slots() {
    use metrilark_ingestion::journal_lifecycle::{slot_pgdata, slot_service};
    use metrilark_ingestion::journal_readback::NodeSlot;
    for (slot, node_slot) in [(Slot::A, NodeSlot::A), (Slot::B, NodeSlot::B)] {
        assert_eq!(slot_pgdata(node_slot), Pgdata::of(slot).path());
        assert_eq!(slot_service(node_slot), Pgdata::of(slot).service());
        assert_eq!(node_slot.as_str(), slot.as_str());
    }
}
