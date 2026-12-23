//! The node actor: its steps name the candidate's own slot, an answer for
//! another step, slot or operation is no proof, and the receipt is written
//! once in the operator's state directory.

use uuid::Uuid;

use super::super::fake::{Scratch, id};
use super::super::node::{NodeError, NodeStep};
use super::super::sim_node::{SYSTEM_IDENTIFIER, SimNode, SimNodes};
use super::{NodeActor, PROMOTIONS};
use crate::restore::core::host_record::Slot;
use crate::restore::core::promote_actor::{LocalActor, Pgdata, PromoteError, PromotionReceipt};

const OPERATION: Uuid = Uuid::from_u128(0x50);

fn nodes() -> SimNodes {
    SimNodes::new(SimNode::standby(None), SimNode::standby(None))
}

fn receipt(fork_lsn: &str) -> PromotionReceipt {
    PromotionReceipt {
        operation: OPERATION,
        assignment: id(40),
        dataset: id(1),
        parent_generation: 3,
        parent_activation: id(30),
        slot: Slot::B,
        target_incarnation: id(21),
        system_identifier: SYSTEM_IDENTIFIER,
        parent_timeline: 1,
        child_timeline: 2,
        fork_lsn: fork_lsn.into(),
    }
}

#[tokio::test]
async fn status_and_promote_go_to_the_candidates_node_with_its_own_slot() {
    let scratch = Scratch::new("actor-steps");
    let nodes = nodes();
    let mut actor = NodeActor::new(nodes.clone(), Slot::B, OPERATION, &scratch.0).expect("actor");
    let status = actor.status(Pgdata::of(Slot::B)).await.expect("status");
    assert!(status.in_recovery);
    assert_eq!(actor.control_plane_in_recovery(), Some(true));
    actor.promote(Pgdata::of(Slot::B)).await.expect("promoted");
    assert_eq!(
        nodes.asked(),
        [
            (Slot::B, NodeStep::ClusterStatus(Slot::B), OPERATION),
            (Slot::B, NodeStep::Promote(Slot::B), OPERATION),
        ]
    );
    assert_eq!(
        actor.promote(Pgdata::of(Slot::A)).await,
        Err(PromoteError::Refused("actor_slot_mismatch"))
    );
    assert_eq!(nodes.asked().len(), 2, "nothing sent for another slot");
}

#[tokio::test]
async fn a_status_for_another_slot_or_operation_is_refused() {
    let scratch = Scratch::new("actor-status");
    let nodes = nodes();
    let mut actor = NodeActor::new(nodes.clone(), Slot::B, OPERATION, &scratch.0).expect("actor");
    let other = serde_json::json!({
        "step": "cluster-status", "slot": "slot_a", "operation": OPERATION,
        "peer_service": "metrilark-journal-a", "system_identifier": 1, "in_recovery": true,
        "timeline": 1, "fork_lsn": null, "control_plane_in_recovery": true,
    });
    for answer in [
        other.to_string(),
        other
            .to_string()
            .replace("slot_a", "slot_b")
            .replace(&OPERATION.to_string(), &Uuid::from_u128(0x51).to_string()),
        "{\"unexpected\":true}".to_owned(),
        "not json".to_owned(),
    ] {
        nodes.set(Slot::B, |node| node.status_override = Some(answer.clone()));
        assert_eq!(
            actor.status(Pgdata::of(Slot::B)).await,
            Err(PromoteError::Refused("cluster_status_unreadable")),
            "{answer}"
        );
    }
}

#[tokio::test]
async fn node_errors_keep_their_verdicts() {
    let scratch = Scratch::new("actor-errors");
    let nodes = nodes();
    let mut actor = NodeActor::new(nodes.clone(), Slot::B, OPERATION, &scratch.0).expect("actor");
    for (error, expected) in [
        (
            NodeError::Refused("node_not_consuming_for_operation"),
            PromoteError::Refused("node_not_consuming_for_operation"),
        ),
        (
            NodeError::Retry("writers_still_running"),
            PromoteError::Actor("writers_still_running"),
        ),
        (
            NodeError::Unreachable("node_unreachable"),
            PromoteError::Actor("node_unreachable"),
        ),
    ] {
        nodes.set(Slot::B, |node| node.refuse = Some(error));
        assert_eq!(actor.promote(Pgdata::of(Slot::B)).await, Err(expected));
    }
}

#[tokio::test]
async fn the_receipt_is_written_once_and_read_back() {
    let scratch = Scratch::new("actor-receipt");
    let mut actor = NodeActor::new(nodes(), Slot::B, OPERATION, &scratch.0).expect("actor");
    assert_eq!(actor.receipt(OPERATION).await, Ok(None));
    let first = receipt("0/3000060");
    actor.write_receipt(&first).await.expect("written");
    actor
        .write_receipt(&first)
        .await
        .expect("same content again");
    assert_eq!(
        actor.write_receipt(&receipt("0/4000000")).await,
        Err(PromoteError::Refused("promotion_receipt_conflict"))
    );
    let mut again = NodeActor::new(nodes(), Slot::B, OPERATION, &scratch.0).expect("again");
    assert_eq!(again.receipt(OPERATION).await, Ok(Some(first)));
    let path = scratch
        .0
        .join(PROMOTIONS)
        .join(format!("{}.json", OPERATION.hyphenated()));
    std::fs::write(&path, b"{\"version\":1}").expect("corrupt");
    assert_eq!(
        again.receipt(OPERATION).await,
        Err(PromoteError::Refused("promotion_receipt_corrupt"))
    );
}

/// Two writers racing with different receipts: exactly one wins, the other
/// is a conflict, and the file holds the winner; no temporary file stays.
#[test]
fn two_racing_writers_never_both_write_the_receipt() {
    let scratch = Scratch::new("actor-race");
    for round in 0..20u32 {
        let operation = Uuid::from_u128(0x1000 + u128::from(round));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let writers: Vec<_> = ["0/3000060", "0/4000000"]
            .into_iter()
            .map(|lsn| {
                let (barrier, dir) = (barrier.clone(), scratch.0.clone());
                std::thread::spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .build()
                        .expect("runtime");
                    let mut actor =
                        NodeActor::new(nodes(), Slot::B, operation, &dir).expect("actor");
                    let receipt = PromotionReceipt {
                        operation,
                        ..receipt(lsn)
                    };
                    barrier.wait();
                    (runtime.block_on(actor.write_receipt(&receipt)), receipt)
                })
            })
            .collect();
        let results: Vec<_> = writers
            .into_iter()
            .map(|writer| writer.join().expect("writer"))
            .collect();
        let won: Vec<_> = results
            .iter()
            .filter(|(result, _)| result.is_ok())
            .collect();
        assert_eq!(won.len(), 1, "round {round}: {results:?}");
        assert!(
            results
                .iter()
                .any(|(result, _)| *result
                    == Err(PromoteError::Refused("promotion_receipt_conflict")))
        );
        let mut reader = NodeActor::new(nodes(), Slot::B, operation, &scratch.0).expect("reader");
        let stored = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(reader.receipt(operation));
        assert_eq!(stored, Ok(Some(won[0].1.clone())));
    }
    let leftovers = std::fs::read_dir(scratch.0.join(PROMOTIONS))
        .expect("receipts")
        .filter(|entry| {
            entry
                .as_ref()
                .is_ok_and(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
        })
        .count();
    assert_eq!(leftovers, 0);
}
