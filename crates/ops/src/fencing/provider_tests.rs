//! Provider fence vectors on the fake provider (4-08 adapter of
//! `promote_local_actor_fixture_vectors`): only the provider's readback for
//! this operation is a fence receipt.

use super::super::Stopped;
use super::super::fake::{DEADLINES, Log, OPERATION, Operator, fenced_node, id, writer};
use super::{
    NodeFence, ProviderError, admit_peer, fence_holds, fence_writer, open_rebuild, readmit_node,
};
use crate::restore::core::host_record::{Slot, State};
use crate::restore::core::promote_actor::FenceReceipt;

#[tokio::test]
async fn provider_fence_adapter_vectors() {
    let old = writer(Slot::A, 10);
    let operation = id(OPERATION);

    // Positive: fenced, read back, and an exact retry does not call again.
    let log = Log::default();
    let mut provider = Operator::new(log.clone());
    let receipt = fence_writer(&mut provider, &old, Slot::B, operation, None, &DEADLINES).await;
    assert_eq!(
        receipt,
        Ok(FenceReceipt {
            operation,
            fenced_slot: Slot::A,
            fenced_activation: old.activation,
        })
    );
    assert_eq!(
        fence_writer(&mut provider, &old, Slot::B, operation, None, &DEADLINES).await,
        receipt
    );
    assert_eq!(log.calls(), ["fence"]);
    // A retired writer is fenced the same way (the rejoin's retry).
    let retired = crate::restore::core::host_record::HostRecord {
        state: State::Retired,
        ..old.clone()
    };
    assert_eq!(
        fence_writer(
            &mut provider,
            &retired,
            Slot::B,
            operation,
            None,
            &DEADLINES
        )
        .await,
        receipt
    );

    // The kept slot (candidate or active writer) is never fenced.
    let log = Log::default();
    let mut provider = Operator::new(log.clone());
    assert_eq!(
        fence_writer(&mut provider, &old, Slot::A, operation, None, &DEADLINES).await,
        Err(Stopped::Closed("fence_target_is_kept"))
    );
    // Only a writer's record names a node to fence.
    let eligible = crate::restore::core::host_record::HostRecord {
        state: State::Eligible,
        ..old.clone()
    };
    assert_eq!(
        fence_writer(
            &mut provider,
            &eligible,
            Slot::B,
            operation,
            None,
            &DEADLINES
        )
        .await,
        Err(Stopped::Closed("fence_target_not_a_writer"))
    );
    assert!(log.calls().is_empty(), "refused before the provider");

    // No answer is no receipt; a refusal is CLOSED.
    for (answer, expected) in [
        (
            ProviderError::Unavailable("provider_timeout"),
            Stopped::Retry("provider_timeout"),
        ),
        (
            ProviderError::Refused("server_locked"),
            Stopped::Closed("server_locked"),
        ),
    ] {
        let mut provider = Operator::new(Log::default());
        provider.fence_answer = Err(answer);
        assert_eq!(
            fence_writer(&mut provider, &old, Slot::B, operation, None, &DEADLINES).await,
            Err(expected)
        );
    }

    // An accepted request the readback does not show is not a fence.
    let mut provider = Operator::new(Log::default());
    provider.fence_lies = true;
    assert_eq!(
        fence_writer(&mut provider, &old, Slot::B, operation, None, &DEADLINES).await,
        Err(Stopped::Closed("fence_unproven"))
    );

    // Half a fence is not one: every cut of ADR-0001 step 3 must show.
    for cut in 0..4 {
        let mut provider = Operator::new(Log::default());
        let mut half = fenced_node(Slot::A, operation);
        match cut {
            0 => half.tang_closed = false,
            1 => half.ingress_closed = false,
            2 => half.wireguard_removed = false,
            _ => half.dns_withdrawn = false,
        }
        provider.nodes[0] = half;
        provider.fence_lies = true;
        assert_eq!(
            fence_writer(&mut provider, &old, Slot::B, operation, None, &DEADLINES).await,
            Err(Stopped::Closed("fence_unproven")),
            "cut {cut}"
        );
    }
    // Power is reported, never required: a dead node cannot be powered off.
    let mut provider = Operator::new(Log::default());
    provider.nodes[0] = NodeFence {
        powered_off: false,
        ..fenced_node(Slot::A, operation)
    };
    assert!(
        fence_writer(&mut provider, &old, Slot::B, operation, None, &DEADLINES)
            .await
            .is_ok()
    );

    // A node fenced for another operation is not this operation's fence.
    let log = Log::default();
    let mut provider = Operator::new(log.clone());
    provider.nodes[0] = fenced_node(Slot::A, id(OPERATION + 1));
    assert_eq!(
        fence_writer(&mut provider, &old, Slot::B, operation, None, &DEADLINES).await,
        Err(Stopped::Closed("fenced_by_another_operation"))
    );
    assert!(log.calls().is_empty());
    // Unless it is the failover that activated the current writer: the
    // rejoin takes that fence as it is.
    let rejoin = id(OPERATION + 10);
    let retired = crate::restore::core::host_record::HostRecord {
        state: State::Retired,
        ..old.clone()
    };
    assert_eq!(
        fence_writer(
            &mut provider,
            &retired,
            Slot::B,
            rejoin,
            Some(id(OPERATION + 1)),
            &DEADLINES
        )
        .await,
        Ok(FenceReceipt {
            operation: id(OPERATION + 1),
            fenced_slot: Slot::A,
            fenced_activation: old.activation,
        })
    );
    assert!(log.calls().is_empty(), "no second fence");
}

/// Review of S19b, item 5: a request that runs out of time is read back.
#[tokio::test]
async fn a_fence_request_past_its_deadline_is_read_back() {
    let old = writer(Slot::A, 10);
    let operation = id(OPERATION);
    let mut landed = Operator::new(Log::default());
    landed.fence_hangs = true;
    assert!(
        fence_writer(&mut landed, &old, Slot::B, operation, None, &DEADLINES)
            .await
            .is_ok(),
        "the fence took effect before the call hung"
    );
    let mut lost = Operator::new(Log::default());
    lost.fence_hangs = true;
    lost.fence_lies = true;
    assert_eq!(
        fence_writer(&mut lost, &old, Slot::B, operation, None, &DEADLINES).await,
        Err(Stopped::Retry("provider_call_timeout"))
    );
}

#[tokio::test]
async fn the_rebuild_opens_only_a_node_that_stays_fenced() {
    let failover = id(OPERATION);
    let rejoin = id(OPERATION + 10);
    let log = Log::default();
    let mut provider = Operator::new(log.clone());
    *provider.node(Slot::A) = fenced_node(Slot::A, failover);
    assert_eq!(
        open_rebuild(&mut provider, Slot::A, rejoin, Some(failover), &DEADLINES).await,
        Ok(())
    );
    let node = *provider.node(Slot::A);
    assert_eq!(
        (node.rebuild, node.operation),
        (Some(rejoin), Some(failover))
    );
    assert!(!node.powered_off && node.tang_closed && node.wireguard_removed);
    // An exact retry reads back and does not call again.
    assert_eq!(
        open_rebuild(&mut provider, Slot::A, rejoin, Some(failover), &DEADLINES).await,
        Ok(())
    );
    assert_eq!(log.calls(), ["open_for_rebuild"]);
    // Another rejoin does not take this rebuild over.
    assert_eq!(
        open_rebuild(&mut provider, Slot::A, id(99), Some(failover), &DEADLINES).await,
        Err(Stopped::Closed("rebuild_opened_by_another_operation"))
    );

    // A node no longer cut off is not opened, nor admitted on.
    let mut lost = Operator::new(Log::default());
    *lost.node(Slot::A) = NodeFence {
        wireguard_removed: false,
        ..fenced_node(Slot::A, failover)
    };
    assert_eq!(
        open_rebuild(&mut lost, Slot::A, rejoin, Some(failover), &DEADLINES).await,
        Err(Stopped::Closed("fence_lost"))
    );
    assert_eq!(
        fence_holds(&mut lost, Slot::A, failover, &DEADLINES).await,
        Err(Stopped::Closed("fence_lost"))
    );
    // An accepted opening the readback does not show is not one.
    let mut lies = Operator::new(Log::default());
    *lies.node(Slot::A) = fenced_node(Slot::A, failover);
    lies.rebuild_lies = true;
    assert_eq!(
        open_rebuild(&mut lies, Slot::A, rejoin, Some(failover), &DEADLINES).await,
        Err(Stopped::Closed("rebuild_open_unproven"))
    );
}

/// Re-review of S19b, follow-up 1: a readmitted node can be fenced again
/// by the next failover. Two cycles: F1 fences A, R1 rebuilds and readmits
/// A, F2 fences B, R2 rebuilds and readmits B, F3 fences A.
#[tokio::test]
async fn two_failover_and_rejoin_cycles_fence_each_node_again() {
    let log = Log::default();
    let mut provider = Operator::new(log.clone());
    let (f1, r1, f2, r2, f3) = (id(101), id(102), id(103), id(104), id(105));
    for (writer, keep, failover, rejoin) in [
        (writer(Slot::A, 10), Slot::B, f1, r1),
        (writer(Slot::B, 21), Slot::A, f2, r2),
    ] {
        let fenced = fence_writer(&mut provider, &writer, keep, failover, None, &DEADLINES).await;
        assert!(fenced.is_ok(), "{fenced:?}");
        let retired = crate::restore::core::host_record::HostRecord {
            state: State::Retired,
            ..writer.clone()
        };
        let kept = fence_writer(
            &mut provider,
            &retired,
            keep,
            rejoin,
            Some(failover),
            &DEADLINES,
        )
        .await;
        assert!(kept.is_ok(), "{kept:?}");
        let slot = writer.slot;
        assert_eq!(
            open_rebuild(&mut provider, slot, rejoin, Some(failover), &DEADLINES).await,
            Ok(())
        );
        assert_eq!(
            admit_peer(&mut provider, slot, rejoin, &DEADLINES).await,
            Ok(())
        );
        assert_eq!(
            readmit_node(&mut provider, slot, rejoin, &DEADLINES).await,
            Ok(())
        );
    }
    let third = fence_writer(
        &mut provider,
        &writer(Slot::A, 11),
        Slot::B,
        f3,
        None,
        &DEADLINES,
    )
    .await;
    assert_eq!(third.map(|receipt| receipt.operation), Ok(f3));
    assert_eq!(
        log.calls(),
        [
            "fence",
            "open_for_rebuild",
            "admit_rebuild_peer",
            "readmit",
            "fence",
            "open_for_rebuild",
            "admit_rebuild_peer",
            "readmit",
            "fence"
        ]
    );
    // An exact retry of a readmit reads back and does not call again.
    assert_eq!(
        readmit_node(&mut provider, Slot::B, r2, &DEADLINES).await,
        Ok(())
    );
    assert_eq!(log.calls().len(), 9);
}

/// Decision 2026-12-18 (1): the rebuild peer is proven by its readback
/// (new key, old key absent, replication port only), on an opened node.
#[tokio::test]
async fn the_rebuild_peer_is_read_back_on_an_opened_node_only() {
    let failover = id(OPERATION);
    let rejoin = id(OPERATION + 10);
    let mut closed = Operator::new(Log::default());
    *closed.node(Slot::A) = fenced_node(Slot::A, failover);
    assert_eq!(
        admit_peer(&mut closed, Slot::A, rejoin, &DEADLINES).await,
        Err(Stopped::Closed("rebuild_not_open"))
    );
    assert_eq!(
        readmit_node(&mut closed, Slot::A, rejoin, &DEADLINES).await,
        Err(Stopped::Closed("rebuild_not_open"))
    );
    let mut lies = Operator::new(Log::default());
    *lies.node(Slot::A) = NodeFence {
        rebuild: Some(rejoin),
        ..fenced_node(Slot::A, failover)
    };
    lies.peer_lies = true;
    assert_eq!(
        admit_peer(&mut lies, Slot::A, rejoin, &DEADLINES).await,
        Err(Stopped::Closed("rebuild_peer_unproven"))
    );
    lies.peers[0] = super::RebuildPeer {
        operation: Some(rejoin),
        new_key: true,
        old_key_absent: true,
        replication_only: false,
        long_term: false,
    };
    assert_eq!(
        admit_peer(&mut lies, Slot::A, rejoin, &DEADLINES).await,
        Err(Stopped::Closed("rebuild_peer_unproven")),
        "a peer open beyond the replication port is not the rebuild peer"
    );
}

/// Review of S19c, 4: the readmit is proven by the key that came back —
/// the reinstalled key is the long-term peer and the old one stays absent.
#[tokio::test]
async fn a_readmit_that_brings_the_old_key_back_is_not_proven() {
    let failover = id(OPERATION);
    let rejoin = id(OPERATION + 10);
    let opened = NodeFence {
        rebuild: Some(rejoin),
        ..fenced_node(Slot::A, failover)
    };
    let mut provider = Operator::new(Log::default());
    *provider.node(Slot::A) = opened;
    assert_eq!(
        admit_peer(&mut provider, Slot::A, rejoin, &DEADLINES).await,
        Ok(())
    );
    assert_eq!(
        super::ProviderFence::read_fact(&mut provider, Slot::A, super::Fact::WireguardRemoved)
            .await,
        Ok(true),
        "the rebuild peer is not a long-term peer"
    );
    provider.readmit_old_key = true;
    assert_eq!(
        readmit_node(&mut provider, Slot::A, rejoin, &DEADLINES).await,
        Err(Stopped::Closed("readmit_unproven"))
    );
    // Its retry finds a readmitted node with the wrong key: still closed.
    assert_eq!(
        readmit_node(&mut provider, Slot::A, rejoin, &DEADLINES).await,
        Err(Stopped::Closed("readmitted_with_another_key"))
    );
    let mut honest = Operator::new(Log::default());
    *honest.node(Slot::A) = opened;
    assert_eq!(
        admit_peer(&mut honest, Slot::A, rejoin, &DEADLINES).await,
        Ok(())
    );
    assert_eq!(
        readmit_node(&mut honest, Slot::A, rejoin, &DEADLINES).await,
        Ok(())
    );
    assert_eq!(
        readmit_node(&mut honest, Slot::A, rejoin, &DEADLINES).await,
        Ok(())
    );
}

#[tokio::test]
async fn a_readmitted_standby_never_accepts_public_traffic() {
    let rejoin = id(OPERATION + 10);
    for (ingress_closed, dns_withdrawn) in [(true, false), (false, true)] {
        let mut provider = Operator::new(Log::default());
        *provider.node(Slot::A) = NodeFence {
            rebuild: Some(rejoin),
            ..fenced_node(Slot::A, id(OPERATION))
        };
        admit_peer(&mut provider, Slot::A, rejoin, &DEADLINES)
            .await
            .expect("admit peer");
        let node = provider.node(Slot::A);
        node.ingress_closed = ingress_closed;
        node.dns_withdrawn = dns_withdrawn;
        assert_eq!(
            readmit_node(&mut provider, Slot::A, rejoin, &DEADLINES).await,
            Err(Stopped::Closed("readmit_unproven"))
        );
        // The provider cleared the tags and returned a long-term peer.
        // That still cannot make this an already proven standby.
        assert_eq!(
            readmit_node(&mut provider, Slot::A, rejoin, &DEADLINES).await,
            Err(Stopped::Closed("rebuild_not_open"))
        );
    }
}
