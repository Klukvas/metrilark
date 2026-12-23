//! A retired writer comes back only as a fresh, wiped volume based on the
//! newest activation; the old record retires only with a fence of itself.

use super::{RebuiltVolume, RejoinFacts, plan_rejoin, retire_fenced};
use crate::restore::core::allocator::{AllocatorError, Meta, Phase};
use crate::restore::core::host_record::{HostRecord, RecordStore, Slot, State};
use crate::restore::core::promote_actor::FenceReceipt;
use uuid::Uuid;

fn id(value: u128) -> Uuid {
    Uuid::from_u128(value)
}

/// e4 on slot b after a promote; slot a held e3.
fn meta() -> Meta {
    Meta {
        dataset: id(1),
        generation: 4,
        activation: id(40),
        phase: Phase::Active,
        active_slot: Slot::B,
        incarnation: id(20),
        designated_target: None,
        target_incarnation: None,
        assignment: None,
        operation: None,
    }
}

fn old_writer(state: State) -> HostRecord {
    HostRecord {
        slot: Slot::A,
        dataset: id(1),
        volume_incarnation: id(10),
        state,
        generation: 3,
        activation: id(30),
        child_generation: None,
        assignment: Some(id(31)),
        operation: None,
        receipt_sha256: "ab".repeat(32),
        registered_lsn: None,
    }
}

fn volume() -> RebuiltVolume {
    RebuiltVolume {
        slot: Slot::A,
        incarnation: id(11),
        wiped: true,
        basebackup_activation: id(40),
        basebackup_start_lsn: 0x0500_0000,
    }
}

fn plan(
    previous: Option<&HostRecord>,
    volume: &RebuiltVolume,
    meta: &Meta,
    assignment: Uuid,
) -> Result<Uuid, AllocatorError> {
    plan_rejoin(&RejoinFacts {
        meta,
        activation_lsn: 0x0400_0000,
        previous,
        volume,
        assignment,
        receipt_sha256: "ab".repeat(32),
    })
    .map(|candidate| candidate.target_incarnation)
}

fn refused(code: &'static str) -> Result<Uuid, AllocatorError> {
    Err(AllocatorError::Refused(code))
}

#[test]
fn shared_core_rejoin_vectors() {
    let retired = old_writer(State::Retired);
    let meta = meta();
    assert_eq!(plan(Some(&retired), &volume(), &meta, id(41)), Ok(id(11)));
    assert_eq!(plan(None, &volume(), &meta, id(41)), Ok(id(11)));
    // The old writer is not retired: no positive fence yet.
    let active = old_writer(State::Active);
    assert_eq!(
        plan(Some(&active), &volume(), &meta, id(41)),
        refused("old_writer_not_retired")
    );
    // Old disk, not wiped, or the active writer's own volume.
    let kept = RebuiltVolume {
        incarnation: id(10),
        ..volume()
    };
    assert_eq!(
        plan(Some(&retired), &kept, &meta, id(41)),
        refused("volume_not_fresh")
    );
    let unwiped = RebuiltVolume {
        wiped: false,
        ..volume()
    };
    assert_eq!(
        plan(None, &unwiped, &meta, id(41)),
        refused("volume_not_fresh")
    );
}

#[test]
fn rejoin_refuses_stale_sources_and_reused_identities() {
    let retired = old_writer(State::Retired);
    let meta = meta();
    // A base backup of the old lineage, or one taken before the activation.
    let old_source = RebuiltVolume {
        basebackup_activation: id(30),
        ..volume()
    };
    assert_eq!(
        plan(None, &old_source, &meta, id(41)),
        refused("stale_basebackup")
    );
    let early = RebuiltVolume {
        basebackup_start_lsn: 0x0300_0000,
        ..volume()
    };
    assert_eq!(
        plan(None, &early, &meta, id(41)),
        refused("stale_basebackup")
    );
    // The active slot, a pending parent, a reused assignment.
    let on_active = RebuiltVolume {
        slot: Slot::B,
        ..volume()
    };
    assert_eq!(
        plan(None, &on_active, &meta, id(41)),
        refused("slot_is_active")
    );
    let pending = Meta {
        phase: Phase::Pending,
        ..meta.clone()
    };
    assert_eq!(
        plan(None, &volume(), &pending, id(41)),
        refused("parent_not_active")
    );
    assert_eq!(
        plan(Some(&retired), &volume(), &meta, id(31)),
        refused("assignment_reused")
    );
}

#[test]
fn a_replacement_registers_against_the_current_assignment() {
    let meta = Meta {
        designated_target: Some(Slot::A),
        target_incarnation: Some(id(12)),
        assignment: Some(id(42)),
        ..meta()
    };
    let candidate = plan_rejoin(&RejoinFacts {
        meta: &meta,
        activation_lsn: 0,
        previous: Some(&old_writer(State::Retired)),
        volume: &volume(),
        assignment: id(43),
        receipt_sha256: "ab".repeat(32),
    })
    .expect("candidate");
    assert_eq!(candidate.expected_assignment, Some(id(42)));
    assert_eq!(candidate.assignment, id(43));
}

#[tokio::test]
async fn only_a_fence_of_this_writer_retires_it() {
    let directory = std::env::temp_dir().join(format!("rejoin-retire-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).expect("dir");
    let lock = RecordStore::new(&directory).lock().expect("lock");
    lock.replace(&old_writer(State::Active)).expect("record");
    let fence = |slot, activation| FenceReceipt {
        operation: id(50),
        fenced_slot: slot,
        fenced_activation: activation,
    };
    assert_eq!(
        retire_fenced(&lock, &fence(Slot::A, id(29))).await,
        Err(AllocatorError::Refused("fence_of_another_writer"))
    );
    assert_eq!(
        retire_fenced(&lock, &fence(Slot::B, id(30))).await,
        Err(AllocatorError::Refused("fence_of_another_writer"))
    );
    let retired = retire_fenced(&lock, &fence(Slot::A, id(30)))
        .await
        .expect("retire");
    assert_eq!(retired.state, State::Retired);
    assert_eq!(lock.read().expect("read"), Some(retired.clone()));
    assert_eq!(
        retire_fenced(&lock, &fence(Slot::A, id(30))).await,
        Ok(retired)
    );
    drop(lock);
    std::fs::remove_dir_all(&directory).expect("cleanup");
}
