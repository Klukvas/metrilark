//! The allocator against an in-memory journal that keeps the SQL helpers'
//! CAS rules, with a real host record directory.

use super::{
    AllocatorError, Candidate, ControlPlaneReadback, JournalPrimary, JournalTarget, Meta, Phase,
    Reserved, allocate, consume, register,
};
use crate::restore::core::host_record::{RecordLock, RecordStore, Slot, State};
use serde_json::{Value, json};
use uuid::Uuid;

fn id(value: u128) -> Uuid {
    Uuid::from_u128(value)
}

const OPERATION: u128 = 50;

#[derive(Default)]
struct Calls {
    register: u32,
    reserve: u32,
    publish: u32,
}

struct Journal {
    meta: Meta,
    calls: Calls,
    refuse_register: bool,
    drift: Option<fn(&mut Meta)>,
}

impl Journal {
    fn e1() -> Self {
        Self {
            meta: Meta {
                dataset: id(1),
                generation: 1,
                activation: id(2),
                phase: Phase::Active,
                active_slot: Slot::A,
                incarnation: id(3),
                designated_target: None,
                target_incarnation: None,
                assignment: None,
                operation: None,
            },
            calls: Calls::default(),
            refuse_register: false,
            drift: None,
        }
    }
}

impl JournalPrimary for Journal {
    async fn meta(&mut self) -> Result<Meta, AllocatorError> {
        Ok(self.meta.clone())
    }

    async fn register_candidate(
        &mut self,
        parent: &Meta,
        expected: Option<Uuid>,
        target: Slot,
        incarnation: Uuid,
        assignment: Uuid,
    ) -> Result<(), AllocatorError> {
        self.calls.register += 1;
        if self.refuse_register
            || parent.generation != self.meta.generation
            || expected != self.meta.assignment
        {
            return Err(AllocatorError::Journal("cas_refused"));
        }
        self.meta.designated_target = Some(target);
        self.meta.target_incarnation = Some(incarnation);
        self.meta.assignment = Some(assignment);
        Ok(())
    }

    async fn flush_lsn(&mut self) -> Result<String, AllocatorError> {
        Ok("0/3000060".into())
    }

    async fn reserve(
        &mut self,
        parent: i32,
        activation: Uuid,
        assignment: Uuid,
        operation: Uuid,
        _evidence: &Value,
    ) -> Result<i32, AllocatorError> {
        self.calls.reserve += 1;
        let meta = &self.meta;
        if meta.generation != parent
            || meta.activation != activation
            || meta.assignment != Some(assignment)
        {
            return Err(AllocatorError::Journal("cas_refused"));
        }
        self.meta = Meta {
            generation: parent + 1,
            activation: id(90),
            phase: Phase::Pending,
            active_slot: meta
                .designated_target
                .ok_or(AllocatorError::Journal("cas_refused"))?,
            incarnation: meta
                .target_incarnation
                .ok_or(AllocatorError::Journal("cas_refused"))?,
            designated_target: None,
            target_incarnation: None,
            assignment: None,
            operation: Some(operation),
            ..meta.clone()
        };
        Ok(parent + 1)
    }

    async fn publish(&mut self, child: i32, operation: Uuid) -> Result<(), AllocatorError> {
        self.calls.publish += 1;
        if self.meta.generation != child || self.meta.operation != Some(operation) {
            return Err(AllocatorError::Journal("cas_refused"));
        }
        self.meta.phase = Phase::Active;
        if let Some(drift) = self.drift {
            drift(&mut self.meta);
        }
        Ok(())
    }
}

/// The standby: replays up to `replayed`, then shows the replayed meta.
struct Target {
    replayed: u64,
    replica: Meta,
    lie: bool,
}

impl JournalTarget for Target {
    async fn await_replay(&mut self, lsn: u64) -> Result<bool, AllocatorError> {
        Ok(self.replayed >= lsn)
    }

    async fn meta(&mut self) -> Result<Meta, AllocatorError> {
        let mut meta = self.replica.clone();
        if self.lie {
            meta.assignment = Some(id(77));
        }
        Ok(meta)
    }
}

struct ControlPlane(bool);

impl ControlPlaneReadback for ControlPlane {
    async fn verified(&mut self, _child: &Reserved) -> Result<bool, AllocatorError> {
        Ok(self.0)
    }
}

fn candidate() -> Candidate {
    Candidate {
        target: Slot::B,
        target_incarnation: id(4),
        assignment: id(5),
        expected_assignment: None,
        receipt_sha256: "cd".repeat(32),
    }
}

fn store(label: &str) -> (RecordStore, std::path::PathBuf) {
    let directory = std::env::temp_dir().join(format!("allocator-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).expect("dir");
    (RecordStore::new(&directory), directory)
}

/// The meta the standby replays after the registration COMMIT.
fn replayed(journal: &Journal) -> Meta {
    Meta {
        designated_target: Some(Slot::B),
        target_incarnation: Some(id(4)),
        assignment: Some(id(5)),
        ..journal.meta.clone()
    }
}

async fn registered(journal: &mut Journal, lock: &RecordLock) -> Result<(), AllocatorError> {
    let mut target = Target {
        replayed: u64::MAX,
        replica: replayed(journal),
        lie: false,
    };
    let record = register(journal, &mut target, lock, &candidate()).await?;
    assert_eq!(record.state, State::Eligible);
    Ok(())
}

#[tokio::test]
async fn the_allocator_resumes_every_step_without_repeating_a_write() {
    let (store, directory) = store("happy");
    let lock = store.lock().expect("lock");
    let mut journal = Journal::e1();
    registered(&mut journal, &lock).await.expect("register");
    // Exact retry of the registration: the record proves it, no second call.
    let mut target = Target {
        replayed: u64::MAX,
        replica: journal.meta.clone(),
        lie: false,
    };
    register(&mut journal, &mut target, &lock, &candidate())
        .await
        .expect("retry");
    assert_eq!(journal.calls.register, 1);
    let consuming = consume(&mut journal, &lock, id(OPERATION))
        .await
        .expect("consume");
    assert_eq!(
        (consuming.state, consuming.child_generation),
        (State::Consuming, Some(2))
    );
    assert_eq!(
        consume(&mut journal, &lock, id(OPERATION)).await,
        Ok(consuming.clone())
    );
    assert_eq!(
        consume(&mut journal, &lock, id(51)).await,
        Err(AllocatorError::Refused("host_record_conflict"))
    );
    let evidence = json!({"version": 1});
    // CP readback not yet verified: reserved, not published, record still consuming.
    let pending = allocate(&mut journal, &mut ControlPlane(false), &lock, &evidence).await;
    assert_eq!(
        pending,
        Err(AllocatorError::Refused("control_plane_readback_pending"))
    );
    assert_eq!(
        (
            journal.meta.phase,
            journal.calls.reserve,
            journal.calls.publish
        ),
        (Phase::Pending, 1, 0)
    );
    assert_eq!(
        lock.read().expect("read").map(|record| record.state),
        Some(State::Consuming)
    );
    // Resume: no second reserve, publish once, record active at e+1.
    let active = allocate(&mut journal, &mut ControlPlane(true), &lock, &evidence)
        .await
        .expect("allocate");
    assert_eq!(
        (active.state, active.generation, active.activation),
        (State::Active, 2, id(90))
    );
    assert_eq!((journal.calls.reserve, journal.calls.publish), (1, 1));
    assert_eq!(
        allocate(&mut journal, &mut ControlPlane(true), &lock, &evidence).await,
        Ok(active)
    );
    assert_eq!((journal.calls.reserve, journal.calls.publish), (1, 1));
    let _ = std::fs::remove_dir_all(directory);
}

#[tokio::test]
async fn no_eligible_record_before_a_proven_registration() {
    for case in ["refused", "replay_timeout", "readback_mismatch"] {
        let (store, directory) = store(case);
        let lock = store.lock().expect("lock");
        let mut journal = Journal::e1();
        journal.refuse_register = case == "refused";
        let replayed_to = if case == "replay_timeout" {
            0
        } else {
            u64::MAX
        };
        let mut target = Target {
            replayed: replayed_to,
            replica: replayed(&journal),
            lie: case == "readback_mismatch",
        };
        let error = register(&mut journal, &mut target, &lock, &candidate())
            .await
            .expect_err(case);
        let code = match case {
            "refused" => AllocatorError::Journal("cas_refused"),
            "replay_timeout" => AllocatorError::Refused("target_replay_timeout"),
            _ => AllocatorError::Refused("target_readback_mismatch"),
        };
        assert_eq!(error, code);
        assert_eq!(
            lock.read(),
            Ok(None),
            "{case}: a marker before the proven COMMIT"
        );
        let _ = std::fs::remove_dir_all(directory);
    }
}

#[tokio::test]
async fn consume_and_allocate_refuse_a_foreign_state() {
    let (store, directory) = store("foreign");
    let lock = store.lock().expect("lock");
    let mut journal = Journal::e1();
    assert_eq!(
        consume(&mut journal, &lock, id(OPERATION)).await,
        Err(AllocatorError::Refused("host_record_missing"))
    );
    registered(&mut journal, &lock).await.expect("register");
    // Another candidate replaced this one on the primary: no consumption.
    journal.meta.assignment = Some(id(6));
    assert_eq!(
        consume(&mut journal, &lock, id(OPERATION)).await,
        Err(AllocatorError::Refused("assignment_not_current"))
    );
    assert_eq!(
        lock.read().expect("read").map(|record| record.state),
        Some(State::Eligible)
    );
    assert_eq!(
        allocate(&mut journal, &mut ControlPlane(true), &lock, &json!({})).await,
        Err(AllocatorError::Refused("host_record_eligible"))
    );
    assert_eq!(journal.calls.reserve, 0);
    let _ = std::fs::remove_dir_all(directory);
}

#[tokio::test]
async fn readback_and_active_retry_bind_the_entire_published_child() {
    let changes: [fn(&mut Meta); 6] = [
        |m| m.dataset = id(63),
        |m| m.generation += 1,
        |m| m.operation = Some(id(64)),
        |m| m.active_slot = Slot::A,
        |m| m.incarnation = id(65),
        |m| m.activation = id(66),
    ];
    for change in changes {
        let (store, directory) = store("drift");
        let lock = store.lock().expect("lock");
        let mut journal = Journal::e1();
        registered(&mut journal, &lock).await.expect("register");
        let original = consume(&mut journal, &lock, id(OPERATION))
            .await
            .expect("consume");
        let evidence = json!({"version": 1});
        let mut cp = ControlPlane(true);
        let parent = journal.meta.clone();
        journal.meta.target_incarnation = Some(id(67));
        assert_eq!(
            consume(&mut journal, &lock, id(OPERATION)).await,
            Err(AllocatorError::Refused("assignment_not_current"))
        );
        assert_eq!(
            allocate(&mut journal, &mut cp, &lock, &evidence).await,
            Err(AllocatorError::Refused("assignment_not_current"))
        );
        assert_eq!(journal.calls.reserve, 0);
        journal.meta = parent;
        let _ = allocate(&mut journal, &mut ControlPlane(false), &lock, &evidence).await;
        let child = journal.meta.clone();
        journal.meta.activation = original.activation;
        assert_eq!(
            allocate(&mut journal, &mut cp, &lock, &evidence).await,
            Err(AllocatorError::Refused("lineage_conflict"))
        );
        journal.meta = child.clone();
        journal.drift = Some(change);
        assert_eq!(
            allocate(&mut journal, &mut cp, &lock, &evidence).await,
            Err(AllocatorError::Refused("publish_readback_mismatch"))
        );
        assert_eq!(lock.read().expect("read"), Some(original));
        journal.meta = Meta {
            phase: Phase::Active,
            ..child
        };
        let active = allocate(&mut journal, &mut cp, &lock, &evidence)
            .await
            .expect("resume");
        change(&mut journal.meta);
        assert_eq!(
            allocate(&mut journal, &mut cp, &lock, &evidence).await,
            Err(AllocatorError::Refused("host_record_conflict"))
        );
        assert_eq!(lock.read().expect("read"), Some(active));
        assert_eq!((journal.calls.reserve, journal.calls.publish), (1, 1));
        let _ = std::fs::remove_dir_all(directory);
    }
}
