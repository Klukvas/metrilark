//! The operator failover on the fake adapters: the fixed order, the resume
//! after a reserve, and the full-seed cap that closes the restore before
//! reserve, publish and admission (PROOF-FULL-SEED-SUPPORT, 4-08 adapter).

use std::sync::{Arc, Mutex};

use metrilark_ingestion::budget_sampler::seed::{Closed, Marker, Operation};

use super::super::Stopped;
use super::super::fake::{
    Actor, DEADLINES, Journal, Log, OPERATION, Operator, SYSTEM_IDENTIFIER, Scratch, Seed,
    candidate, certificate, id, meta, open_node, seed_plan, writer,
};
use super::super::provider::ProviderError;
use super::{Failover, Sides, failover};
use crate::restore::core::host_record::{RecordLock, Slot, State};
use crate::restore::core::promote_actor::FrozenCandidate;

/// The full post-promotion proof of risk 2-18, above the 256 MiB cap.
const FULL_PROOF_BYTES: u64 = 724_275_461;

struct World {
    log: Log,
    journal: Journal,
    actor: Actor,
    seed: Seed,
    operator: Operator,
    plan: Operation,
    record: RecordLock,
    _scratch: Scratch,
}

impl World {
    fn new(label: &str) -> Self {
        let log = Log::default();
        let scratch = Scratch::new(label);
        let record = scratch.store("slot_b").lock().expect("lock");
        record.replace(&candidate()).expect("eligible candidate");
        let sampler = Arc::new(Mutex::new(false));
        Self {
            journal: Journal {
                log: log.clone(),
                meta: Arc::new(Mutex::new(meta())),
                sampler: Arc::clone(&sampler),
                reserve_refusal: None,
            },
            actor: Actor {
                log: log.clone(),
                promoted: false,
                receipt: None,
            },
            seed: Seed {
                log: log.clone(),
                hold: Ok(()),
                hang_apply: false,
                close: Ok(()),
                connected: sampler,
            },
            operator: Operator::new(log.clone()),
            plan: seed_plan(),
            record,
            log,
            _scratch: scratch,
        }
    }

    async fn run(&mut self) -> Result<Marker, Stopped> {
        let old_writer = writer(Slot::A, 10);
        let frozen = FrozenCandidate {
            system_identifier: SYSTEM_IDENTIFIER,
            parent_timeline: 1,
        };
        let plan = Failover {
            operation: id(OPERATION),
            record: &self.record,
            old_writer: &old_writer,
            frozen: &frozen,
            seed: &self.plan,
            deadlines: DEADLINES,
        };
        let sides = Sides {
            journal: &mut self.journal,
            actor: &mut self.actor,
            seed: &mut self.seed,
            operator: &mut self.operator,
        };
        failover(sides, &plan).await
    }

    fn state(&self) -> State {
        self.record.read().expect("read").expect("record").state
    }

    /// Nothing past the cap: no reserve, publish or admission, the target
    /// stays consuming on generation 3.
    fn assert_closed_before_reserve(&self) {
        for call in ["close_session", "reserve", "publish", "open_admission"] {
            assert!(!self.log.has(call), "{call}: {:?}", self.log.calls());
        }
        assert_eq!(self.state(), State::Consuming);
        assert_eq!(self.journal.meta.lock().expect("meta").generation, 3);
        assert!(self.operator.admission.is_none());
    }
}

#[tokio::test]
async fn operator_adapter_full_seed_cap() {
    // Below the cap: the whole failover, in the fixed order.
    let mut below = World::new("cap-below");
    let marker = below.run().await.expect("failover below the cap");
    let order = [
        "hold",
        "fence",
        "stop_applications",
        "close_pools",
        "writer_sessions",
        "promote",
        "capture",
        "close_session",
        "reserve",
        "cp_readback",
        "publish",
        "ledger_restore",
        "read_pin",
        "stage",
        "apply",
        "read_verified",
        "read_window",
        "publish_pin",
        "read_pin",
        "close_session",
        "open_admission",
    ];
    assert_eq!(below.log.calls(), order);
    assert_eq!(below.state(), State::Active);
    assert_eq!(below.operator.admission, Some(marker));

    // The adapter refuses the full proof at the cap: CLOSED, the hold is
    // released, and nothing is reserved, published or admitted.
    let mut refused = World::new("cap-refused");
    refused.operator.proof = Err(Closed::Cap);
    let stopped = refused.run().await.expect_err("above the cap");
    assert_eq!(stopped, Stopped::Seed(Closed::Cap));
    assert!(stopped.is_closed());
    assert!(refused.log.at("release") > refused.log.at("capture"));
    refused.assert_closed_before_reserve();

    // A certificate above the cap is CLOSED whatever the adapter said: the
    // cap is bytes.
    let mut oversized = World::new("cap-bytes");
    oversized.operator.proof = Ok(certificate(FULL_PROOF_BYTES));
    assert_eq!(oversized.run().await, Err(Stopped::Seed(Closed::Cap)));
    assert!(oversized.log.has("release"));
    oversized.assert_closed_before_reserve();

    // No space for the hold itself: CLOSED before the fence and the
    // promotion, with nothing held to release.
    let mut no_space = World::new("cap-hold");
    no_space.seed.hold = Err(Closed::Cap);
    assert_eq!(no_space.run().await, Err(Stopped::Seed(Closed::Cap)));
    assert_eq!(no_space.log.calls(), ["hold", "discard"]);
    assert!(!*no_space.seed.connected.lock().expect("sampler"));
    no_space.assert_closed_before_reserve();

    // A retry after the cap stays CLOSED and still reserves nothing.
    assert_eq!(refused.run().await, Err(Stopped::Seed(Closed::Cap)));
    refused.assert_closed_before_reserve();
}

#[tokio::test]
async fn a_retry_after_the_reserve_resumes_without_a_second_promotion() {
    let mut world = World::new("resume");
    let first = world.run().await.expect("first run");
    let calls = world.log.calls().len();
    assert_eq!(world.run().await, Ok(first));
    let again = &world.log.calls()[calls..];
    assert_eq!(
        again,
        [
            "ledger_restore",
            "read_pin",
            "confirm_window",
            "read_pin",
            "close_session",
            "open_admission"
        ],
        "an exact retry only reads back the journal steps"
    );
}

#[tokio::test]
async fn a_closed_fence_releases_the_hold_and_an_unknown_one_keeps_it() {
    let mut refused = World::new("fence-refused");
    refused.operator.fence_answer = Err(ProviderError::Refused("server_locked"));
    assert_eq!(refused.run().await, Err(Stopped::Closed("server_locked")));
    assert!(refused.log.has("release"));
    assert!(!refused.log.has("promote"));

    let mut silent = World::new("fence-silent");
    silent.operator.fence_answer = Err(ProviderError::Unavailable("provider_timeout"));
    assert_eq!(silent.run().await, Err(Stopped::Retry("provider_timeout")));
    assert!(!silent.log.has("release"), "a retry keeps the hold");
    assert!(!silent.log.has("promote"));
    silent.operator.fence_answer = Ok(());
    assert!(silent.run().await.is_ok(), "the same operation resumes");
}

#[tokio::test]
async fn writers_left_after_the_drain_stop_before_the_promotion() {
    let mut world = World::new("drain");
    world.operator.sessions_left = 2;
    assert_eq!(
        world.run().await,
        Err(Stopped::Retry("writer_sessions_left"))
    );
    assert!(!world.log.has("promote"));
    assert!(world.log.at("close_pools") > world.log.at("stop_applications"));
    world.operator.sessions_left = 0;
    assert!(world.run().await.is_ok());
}

#[tokio::test]
async fn the_seed_operation_must_be_the_journal_operation() {
    let mut world = World::new("seed-operation");
    world.plan.operation_id = id(OPERATION + 1);
    assert_eq!(
        world.run().await,
        Err(Stopped::Closed("seed_operation_mismatch"))
    );
    assert!(world.log.calls().is_empty());
    assert_eq!(world.state(), State::Eligible);
}

/// Review of S19b, item 3: a CLOSED verdict after the hold but before the
/// reserve commits releases the hold; an unknown one keeps it.
#[tokio::test]
async fn a_closed_verdict_before_the_reserve_commits_releases_the_hold() {
    let mut refused = World::new("reserve-refused");
    refused.journal.reserve_refusal = Some("cas_refused");
    assert_eq!(refused.run().await, Err(Stopped::Closed("cas_refused")));
    assert!(refused.log.at("release") > refused.log.at("reserve"));
    assert!(!refused.log.has("publish") && refused.operator.admission.is_none());

    let mut session = World::new("close-refused");
    session.seed.close = Err(Closed::Conflict);
    assert_eq!(session.run().await, Err(Stopped::Seed(Closed::Conflict)));
    assert!(session.log.at("release") > session.log.at("close_session"));
    assert!(!session.log.has("reserve"));

    // A lost connection says nothing: the hold stays for the retry.
    let mut lost = World::new("reserve-lost");
    lost.journal.reserve_refusal = Some("db_connection");
    assert_eq!(lost.run().await, Err(Stopped::Retry("db_connection")));
    assert!(!lost.log.has("release"));
    lost.journal.reserve_refusal = None;
    assert!(lost.run().await.is_ok(), "the same operation resumes");
}

/// Review of S19b, items 5 and 6: a stop between the promotion and the
/// reserve (here the proof capture past its deadline) resumes from the
/// actor's receipt; the fake actor refuses a second promotion.
#[tokio::test]
async fn a_stop_between_promote_and_reserve_resumes_without_a_second_promotion() {
    let mut world = World::new("promote-reserve");
    world.operator.capture_hangs = true;
    assert_eq!(
        world.run().await,
        Err(Stopped::Retry("proof_capture_timeout"))
    );
    assert!(world.log.has("promote") && !world.log.has("reserve"));
    assert!(!world.log.has("release"), "unknown: the hold stays");
    world.operator.capture_hangs = false;
    world.run().await.expect("resumed failover");
    let promotions = world
        .log
        .calls()
        .iter()
        .filter(|call| **call == "promote")
        .count();
    assert_eq!(promotions, 1);
}

/// Review of S19b, item 7: admission opens only while the fence still holds,
/// also on a run that resumes after the reserve.
#[tokio::test]
async fn admission_needs_the_fence_to_still_hold() {
    let mut world = World::new("fence-before-admission");
    world.run().await.expect("failover");
    let admissions = world
        .log
        .calls()
        .iter()
        .filter(|call| **call == "open_admission")
        .count();
    *world.operator.node(Slot::A) = open_node(Slot::A);
    assert_eq!(world.run().await, Err(Stopped::Closed("fence_lost")));
    let again = world
        .log
        .calls()
        .iter()
        .filter(|call| **call == "open_admission")
        .count();
    assert_eq!(again, admissions, "no admission without the fence");
}

/// Review of S19b, item 7: the failover future can run on a spawned task.
#[test]
fn the_failover_future_is_send() {
    fn is_send<T: Send>(_: &T) {}
    let mut world = World::new("send");
    let future = world.run();
    is_send(&future);
}

#[tokio::test]
async fn admission_requires_durable_readback_and_reuses_the_original_pin_after_a_lost_reply() {
    let mut missing = World::new("window-missing");
    missing.operator.forget_pin = true;
    assert_eq!(missing.run().await, Err(Stopped::Seed(Closed::Conflict)));
    assert!(!missing.log.has("open_admission"));
    let mut lost = World::new("window-lost");
    lost.operator.lost_pin_reply = true;
    assert_eq!(lost.run().await, Err(Stopped::Seed(Closed::Session)));
    assert!(!lost.log.has("open_admission"));
    assert!(lost.operator.pin.is_some());
    lost.run().await.expect("resume after lost receipt");
    let calls = lost.log.calls();
    for once in [
        "apply",
        "read_window",
        "publish_pin",
        "confirm_window",
        "open_admission",
    ] {
        assert_eq!(
            calls.iter().filter(|call| **call == once).count(),
            1,
            "{once}"
        );
    }
    let mut wrong = World::new("window-other");
    wrong.operator.pin = Some(id(500));
    assert_eq!(wrong.run().await, Err(Stopped::Seed(Closed::Conflict)));
    for never in ["apply", "read_window", "publish_pin", "open_admission"] {
        assert!(!wrong.log.has(never));
    }
}

#[tokio::test]
async fn timed_out_apply_discards_the_writer_before_retry() {
    let mut world = World::new("apply-timeout");
    world.seed.hang_apply = true;
    assert_eq!(
        world.run().await,
        Err(Stopped::Retry("seed_readback_timeout"))
    );
    assert!(world.log.has("discard"));
    assert!(!*world.seed.connected.lock().expect("sampler"));
    assert!(!world.log.has("open_admission"));
    assert_eq!(world.operator.pin, None);
    world.seed.hang_apply = false;
    world.run().await.expect("fresh session");
    assert!(!*world.seed.connected.lock().expect("sampler"));
}
