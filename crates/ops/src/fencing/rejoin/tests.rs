//! The operator rejoin on the fake adapters (4-08 procedure of
//! `shared_core_rejoin_vectors`). The provider starts where a failover
//! left it: slot a fenced by the failover operation. The slot's record
//! directory is one path before and after the rebuild.

use std::sync::{Arc, Mutex};

use uuid::Uuid;

use super::super::Stopped;
use super::super::fake::{
    DEADLINES, Journal, Log, OPERATION, Operator, Rebuild, Replica, Scratch, fenced_node, id,
    open_node, writer,
};
use super::super::snapshot::{RejoinState, RetiredSnapshot};
use super::{Rejoin, WriterStop, rejoin};
use crate::restore::core::allocator::{Candidate, Meta, Phase};
use crate::restore::core::host_record::{HostRecord, RecordLock, RecordStore, Slot, State};
use crate::restore::core::rejoin::RebuiltVolume;

const REJOIN: u128 = OPERATION + 10;

/// e4 active on slot b after failover `OPERATION`; nothing registered.
fn after_failover() -> Meta {
    Meta {
        dataset: id(1),
        generation: 4,
        activation: id(90),
        phase: Phase::Active,
        active_slot: Slot::B,
        incarnation: id(21),
        designated_target: None,
        target_incarnation: None,
        assignment: None,
        operation: Some(id(OPERATION)),
    }
}

fn fresh() -> RebuiltVolume {
    RebuiltVolume {
        slot: Slot::A,
        incarnation: id(11),
        wiped: true,
        basebackup_activation: id(90),
        basebackup_start_lsn: 0x0600_0000,
    }
}

/// The node's `stop-writers`: answers `done` every time it is asked (the
/// node's own step is idempotent), unless `outcomes` holds an answer for
/// this call. Records the host record's state at the moment it ran, to
/// prove the retire had not happened yet.
struct Stopper {
    log: Log,
    record_dir: std::path::PathBuf,
    /// Answers for the next calls, in order; empty means `done`.
    outcomes: Vec<Result<(), Stopped>>,
    seen: Vec<(Slot, Uuid, Option<State>)>,
}

impl WriterStop for Stopper {
    async fn stop_writers(&mut self, slot: Slot, operation: Uuid) -> Result<(), Stopped> {
        self.log.push("stop_writers");
        let state = RecordStore::new(self.record_dir.clone())
            .read()
            .expect("record")
            .map(|record| record.state);
        self.seen.push((slot, operation, state));
        if self.outcomes.is_empty() {
            Ok(())
        } else {
            self.outcomes.remove(0)
        }
    }
}

struct World {
    log: Log,
    stopper: Stopper,
    meta: Arc<Mutex<Meta>>,
    provider: Operator,
    rebuild: Rebuild,
    store: RecordStore,
    /// The slot's record lock, held for every run as the CLI holds it.
    lock: RecordLock,
    snapshot: RetiredSnapshot,
    _scratch: Scratch,
}

impl World {
    fn new(label: &str, old: Option<HostRecord>, volume: RebuiltVolume) -> Self {
        let log = Log::default();
        let scratch = Scratch::new(&format!("rejoin-{label}"));
        let store = scratch.store("slot_a");
        if let Some(record) = &old {
            store
                .lock()
                .expect("lock")
                .replace(record)
                .expect("old writer");
        }
        let state = scratch.0.join("operator_state");
        std::fs::create_dir_all(&state).expect("state dir");
        let mut provider = Operator::new(log.clone());
        *provider.node(Slot::A) = fenced_node(Slot::A, id(OPERATION));
        Self {
            meta: Arc::new(Mutex::new(after_failover())),
            provider,
            stopper: Stopper {
                log: log.clone(),
                record_dir: scratch.0.join("slot_a"),
                outcomes: Vec::new(),
                seen: Vec::new(),
            },
            rebuild: Rebuild {
                log: log.clone(),
                record_dir: scratch.0.join("slot_a"),
                volume,
                fail_basebackup: None,
            },
            snapshot: RetiredSnapshot::new(state, Slot::A),
            lock: store.lock().expect("slot lock"),
            store,
            log,
            _scratch: scratch,
        }
    }

    async fn run(&mut self) -> Result<HostRecord, Stopped> {
        let mut primary = Journal {
            log: self.log.clone(),
            meta: Arc::clone(&self.meta),
            sampler: Arc::new(Mutex::new(false)),
            reserve_refusal: None,
        };
        let mut replica = Replica {
            meta: Arc::clone(&self.meta),
        };
        let plan = Rejoin {
            operation: id(REJOIN),
            slot: Slot::A,
            record: &self.lock,
            snapshot: &self.snapshot,
            assignment: id(41),
            activation_lsn: 0x0500_0000,
            receipt_sha256: "ab".repeat(32),
            deadlines: DEADLINES,
        };
        rejoin(
            &mut primary,
            &mut replica,
            &mut self.provider,
            &mut self.stopper,
            &mut self.rebuild,
            &plan,
        )
        .await
    }

    fn record(&self) -> Option<HostRecord> {
        self.store.read().expect("record")
    }

    fn meta(&self) -> Meta {
        self.meta.lock().expect("meta").clone()
    }

    fn calls(&self) -> Vec<&'static str> {
        self.log.calls()
    }
}

fn retired(record: &HostRecord) -> HostRecord {
    HostRecord {
        state: State::Retired,
        ..record.clone()
    }
}

#[tokio::test]
async fn operator_rejoin_adapter() {
    let old_writer = writer(Slot::A, 10);

    // Positive, after a real failover: its fence is taken as it is, the
    // node is opened for the rebuild, wiped, rebuilt and registered.
    let mut done = World::new("positive", Some(old_writer.clone()), fresh());
    let eligible = done.run().await.expect("rejoin");
    assert_eq!(
        done.calls(),
        [
            "stop_writers",
            "open_for_rebuild",
            "wipe",
            "admit_rebuild_peer",
            "basebackup",
            "register",
            "readmit"
        ]
    );
    assert_eq!(
        done.stopper.seen,
        [(Slot::A, id(REJOIN), Some(State::Active))],
        "stop-writers of the rejoin's operation, before the retire"
    );
    assert_eq!(
        (eligible.slot, eligible.state, eligible.volume_incarnation),
        (Slot::A, State::Eligible, id(11))
    );
    assert_eq!(eligible.assignment, Some(id(41)));
    assert_eq!(
        done.record(),
        Some(eligible.clone()),
        "one record directory"
    );
    let meta = done.meta();
    assert_eq!(
        (meta.designated_target, meta.target_incarnation),
        (Some(Slot::A), Some(id(11)))
    );
    // Readmitted as a standby: Tang and WireGuard back, no tags; ingress
    // and DNS stay withdrawn.
    let node = *done.provider.node(Slot::A);
    assert_eq!((node.operation, node.rebuild), (None, None));
    assert!(!node.tang_closed && !node.wireguard_removed);
    assert!(node.ingress_closed && node.dns_withdrawn);
    assert_eq!(done.snapshot.read(), Ok(None), "dropped after the register");
    // An exact retry after it finished changes nothing.
    assert_eq!(done.run().await, Ok(eligible));
    assert_eq!(done.calls().len(), 7);

    // A node no failover fenced is fenced by the rejoin itself.
    let mut unfenced = World::new("own-fence", Some(old_writer.clone()), fresh());
    *unfenced.provider.node(Slot::A) = open_node(Slot::A);
    unfenced.run().await.expect("rejoin");
    assert_eq!(
        unfenced.calls(),
        [
            "fence",
            "stop_writers",
            "open_for_rebuild",
            "wipe",
            "admit_rebuild_peer",
            "basebackup",
            "register",
            "readmit"
        ]
    );
    // No proven fence: nothing retired, nothing wiped.
    let mut lies = World::new("unfenced", Some(old_writer.clone()), fresh());
    *lies.provider.node(Slot::A) = open_node(Slot::A);
    lies.provider.fence_lies = true;
    assert_eq!(lies.run().await, Err(Stopped::Closed("fence_unproven")));
    assert_eq!(lies.calls(), ["fence"]);
    assert_eq!(
        lies.record().map(|record| record.state),
        Some(State::Active)
    );
    assert_eq!(lies.snapshot.read(), Ok(None));
    // A fence of an operation that is neither this rejoin nor the failover.
    let mut foreign = World::new("foreign", Some(old_writer.clone()), fresh());
    *foreign.provider.node(Slot::A) = fenced_node(Slot::A, id(77));
    assert_eq!(
        foreign.run().await,
        Err(Stopped::Closed("fenced_by_another_operation"))
    );
    assert!(foreign.calls().is_empty());

    // Only a fresh wiped volume from the latest activation registers.
    for (label, volume, code) in [
        (
            "stale",
            RebuiltVolume {
                basebackup_activation: id(30),
                ..fresh()
            },
            "stale_basebackup",
        ),
        (
            "not-wiped",
            RebuiltVolume {
                wiped: false,
                ..fresh()
            },
            "volume_not_fresh",
        ),
        (
            "old-disk",
            RebuiltVolume {
                incarnation: id(10),
                ..fresh()
            },
            "volume_not_fresh",
        ),
        (
            "before-activation",
            RebuiltVolume {
                basebackup_start_lsn: 0x0400_0000,
                ..fresh()
            },
            "stale_basebackup",
        ),
    ] {
        let mut refused = World::new(label, Some(old_writer.clone()), volume);
        assert_eq!(refused.run().await, Err(Stopped::Closed(code)), "{label}");
        assert!(!refused.log.has("register"), "{label}");
        assert_eq!(refused.meta().designated_target, None, "{label}");
    }

    // The active writer's slot is never rebuilt, and an empty slot without
    // the snapshot has no proof its old writer was retired.
    let mut active = World::new("active", Some(old_writer.clone()), fresh());
    active.meta.lock().expect("meta").active_slot = Slot::A;
    assert_eq!(active.run().await, Err(Stopped::Closed("slot_is_active")));
    assert!(active.calls().is_empty());
    let mut missing = World::new("missing", None, fresh());
    assert_eq!(
        missing.run().await,
        Err(Stopped::Closed("old_record_missing"))
    );
    assert!(missing.calls().is_empty());
}

/// Review of S19b, blocker 2: a crash after the wipe resumes from the
/// snapshot, with no second fence and no second opening.
#[tokio::test]
async fn a_crash_after_the_wipe_resumes_from_the_snapshot() {
    let old_writer = writer(Slot::A, 10);
    let mut world = World::new("after-wipe", Some(old_writer.clone()), fresh());
    world.rebuild.fail_basebackup = Some(Stopped::Retry("basebackup_interrupted"));
    assert_eq!(
        world.run().await,
        Err(Stopped::Retry("basebackup_interrupted"))
    );
    assert_eq!(world.record(), None, "wiped");
    let kept = world.snapshot.read().expect("snapshot").expect("kept");
    assert_eq!(kept.retired, retired(&old_writer));
    assert_eq!(kept.candidate, None);

    let eligible = world.run().await.expect("resumed rejoin");
    assert_eq!(eligible.volume_incarnation, id(11));
    assert_eq!(
        world.calls(),
        [
            "stop_writers",
            "open_for_rebuild",
            "wipe",
            "admit_rebuild_peer",
            "basebackup",
            "wipe",
            "basebackup",
            "register",
            "readmit"
        ]
    );
    assert_eq!(world.snapshot.read(), Ok(None));
}

/// Review of S19b, blocker 2: a stop after the register (before or after
/// its record was written) resumes through the register's exact retry,
/// never a second wipe, and is idempotent on one record directory.
#[tokio::test]
async fn a_crash_after_the_register_resumes_without_a_second_rebuild() {
    let old_writer = writer(Slot::A, 10);
    let mut world = World::new("after-register", Some(old_writer.clone()), fresh());
    let eligible = world.run().await.expect("rejoin");
    let calls = world.calls().len();
    let saved = RejoinState {
        operation: id(REJOIN),
        assignment: id(41),
        retired: retired(&old_writer),
        candidate: Some(Candidate {
            target: Slot::A,
            target_incarnation: id(11),
            assignment: id(41),
            expected_assignment: None,
            receipt_sha256: "ab".repeat(32),
        }),
    };

    // Stopped after the record was written, before the snapshot went.
    world.snapshot.write(&saved).expect("snapshot");
    assert_eq!(world.run().await, Ok(eligible.clone()));
    assert_eq!(world.calls().len(), calls, "nothing runs again");
    assert_eq!(world.snapshot.read(), Ok(None));

    // Stopped after the SQL commit, before the record was written.
    world.snapshot.write(&saved).expect("snapshot");
    std::fs::remove_file(world.rebuild.record_dir.join("host.record")).expect("no record yet");
    assert_eq!(world.run().await, Ok(eligible));
    assert_eq!(
        &world.calls()[calls..],
        ["register"],
        "the SQL exact retry only"
    );
    assert_eq!(world.snapshot.read(), Ok(None));

    // Another rejoin's snapshot is never taken over.
    world
        .snapshot
        .write(&RejoinState {
            operation: id(99),
            ..saved
        })
        .expect("snapshot");
    assert_eq!(
        world.run().await,
        Err(Stopped::Closed("rejoin_snapshot_of_another_operation"))
    );
}

#[test]
fn the_snapshot_keeps_only_a_retired_record_of_its_slot() {
    let scratch = Scratch::new("snapshot");
    let snapshot = RetiredSnapshot::new(&scratch.0, Slot::A);
    let state = |record: HostRecord| RejoinState {
        operation: id(7),
        assignment: id(41),
        retired: record,
        candidate: None,
    };
    for record in [writer(Slot::A, 10), retired(&writer(Slot::B, 10))] {
        assert_eq!(
            snapshot.write(&state(record)),
            Err(Stopped::Closed("rejoin_snapshot_invalid"))
        );
    }
    assert_eq!(snapshot.read(), Ok(None));
    let good = state(retired(&writer(Slot::A, 10)));
    snapshot.write(&good).expect("write");
    assert_eq!(snapshot.read(), Ok(Some(good)));
    std::fs::write(scratch.0.join("rejoin-slot_a.snapshot"), b"{}").expect("corrupt");
    assert_eq!(
        snapshot.read(),
        Err(Stopped::Closed("rejoin_snapshot_corrupt"))
    );
    assert_eq!(snapshot.remove(), Ok(()));
    assert_eq!(snapshot.remove(), Ok(()), "absent counts as removed");
    let _running = snapshot.lock().expect("lock");
    assert_eq!(
        snapshot.lock().map(|_| ()),
        Err(Stopped::Retry("rejoin_running"))
    );
}

/// The node refuses `stop-writers`: the retire is never sent, nothing is
/// saved, opened or wiped, and the old writer's record stays active. A
/// refusal closes the run; the same operation can be run again after a
/// person looked.
#[tokio::test]
async fn a_refused_stop_never_reaches_the_retire() {
    let mut world = World::new("stop-refused", Some(writer(Slot::A, 10)), fresh());
    world.stopper.outcomes = vec![Err(Stopped::Closed("writers_still_running"))];
    assert_eq!(
        world.run().await,
        Err(Stopped::Closed("writers_still_running"))
    );
    assert_eq!(world.calls(), ["stop_writers"]);
    assert_eq!(
        world.record().map(|record| record.state),
        Some(State::Active)
    );
    assert_eq!(world.snapshot.read(), Ok(None));
    assert_eq!(world.meta().designated_target, None);
}

/// A lost answer to `stop-writers` changes nothing: the run is retried
/// with the same operation, the stop is sent again, and the node answers
/// `done` again (the step is idempotent there), then the rejoin completes.
#[tokio::test]
async fn a_stop_with_a_lost_answer_is_sent_again() {
    let mut world = World::new("stop-lost", Some(writer(Slot::A, 10)), fresh());
    world.stopper.outcomes = vec![Err(Stopped::Retry("node_unreachable"))];
    assert_eq!(world.run().await, Err(Stopped::Retry("node_unreachable")));
    assert_eq!(world.calls(), ["stop_writers"]);
    assert_eq!(
        world.record().map(|record| record.state),
        Some(State::Active)
    );
    world.run().await.expect("retried rejoin");
    assert_eq!(
        world
            .calls()
            .iter()
            .filter(|call| **call == "stop_writers")
            .count(),
        2
    );
    assert!(
        world
            .stopper
            .seen
            .iter()
            .all(|(slot, operation, _)| (*slot, *operation) == (Slot::A, id(REJOIN)))
    );
    assert!(world.log.at("stop_writers") < world.log.at("open_for_rebuild"));
}

/// A record that an earlier run already retired is stopped again before
/// the retire's exact retry (decision D2): an application may have started
/// since, and the node step is idempotent.
#[tokio::test]
async fn a_record_already_retired_is_stopped_again() {
    let mut world = World::new(
        "already-retired",
        Some(retired(&writer(Slot::A, 10))),
        fresh(),
    );
    world.run().await.expect("rejoin");
    assert_eq!(
        world.stopper.seen,
        [(Slot::A, id(REJOIN), Some(State::Retired))],
        "one stop of the rejoin's operation, on the retired record"
    );
    assert!(world.log.at("stop_writers") < world.log.at("open_for_rebuild"));

    // A refused stop keeps the retired record and saves nothing.
    let mut refused = World::new(
        "already-retired-refused",
        Some(retired(&writer(Slot::A, 10))),
        fresh(),
    );
    refused.stopper.outcomes = vec![Err(Stopped::Closed("writer_step_unconfirmed"))];
    assert_eq!(
        refused.run().await,
        Err(Stopped::Closed("writer_step_unconfirmed"))
    );
    assert_eq!(refused.calls(), ["stop_writers"]);
    assert_eq!(refused.snapshot.read(), Ok(None));
}
