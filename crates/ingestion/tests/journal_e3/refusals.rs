//! Known-state refusals roll back and keep the connection (same backend pid);
//! the unknown-state paths (EOF, timeout in flight, drop, COMMIT) are in discard.rs.
use crate::support::{
    Batch, Event, Harness, Outcome, admin, await_backend_gone, engine_error, environment, event_id,
    exec, harness, outcomes, production, write_now,
};
use metrilark_ingestion::journal_pg::{
    EngineError, EventKeyInsert, Gate, InsertPlan, Step, TestHooks, WriteFailure,
};
use std::sync::{Arc, Mutex};
use tokio::time::Instant;
use uuid::Uuid;

fn pids(trace: &Arc<Mutex<Vec<Step>>>) -> Vec<i32> {
    let steps = trace.lock().expect("trace");
    steps
        .iter()
        .filter_map(|step| {
            if let Step::BackendPid(pid) = step {
                Some(*pid)
            } else {
                None
            }
        })
        .collect()
}

fn traced() -> (TestHooks, Arc<Mutex<Vec<Step>>>) {
    let trace = Arc::new(Mutex::new(Vec::new()));
    (
        TestHooks {
            trace: Some(Arc::clone(&trace)),
            ..TestHooks::default()
        },
        trace,
    )
}

/// Resolver that plans an event key the request never locked (InvalidPlan).
async fn foreign_plan(harness: &Harness, batch: &Batch) -> EngineError {
    let request = batch.request(harness.origin, Instant::now());
    let result = harness
        .engine
        .write(request, |_| -> Result<InsertPlan<()>, ()> {
            Ok(InsertPlan {
                output: (),
                event_keys: vec![EventKeyInsert {
                    environment_id: Uuid::nil(),
                    source_class: 1,
                    event_id: "e3-unlocked-0000000001".into(),
                    organization_id: Uuid::nil(),
                    fp_tag: [0; 16],
                    kid: 1,
                    fp_v: 1,
                    cleaner_version: 1,
                }],
                business_keys: vec![],
                records: vec![],
            })
        })
        .await;
    match result {
        Err(WriteFailure::Engine(error)) => error,
        _ => panic!("unbound plan must be refused"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn known_refusals_roll_back_and_reuse_the_connection() {
    let (hooks, trace) = traced();
    let mut harness = harness(1, production(), hooks).await;
    let env = environment();
    let first = Batch::new(env, vec![Event::new(&event_id("known"))]);
    assert_eq!(
        outcomes(write_now(&harness, &first).await).0,
        vec![Outcome::Accepted]
    );
    // AdmissionClosed: engine check after a successful statement.
    let real = harness.origin;
    harness.origin.epoch += 1;
    let refused = Batch::new(env, vec![Event::new(&event_id("closed"))]);
    assert_eq!(
        engine_error(write_now(&harness, &refused).await),
        EngineError::AdmissionClosed
    );
    harness.origin = real;
    // InvalidPlan: plan outside the locked domain, before any insert.
    let plan = Batch::new(env, vec![Event::new(&event_id("plan"))]);
    assert!(matches!(
        foreign_plan(&harness, &plan).await,
        EngineError::InvalidPlan(_)
    ));
    // KeyLockTimeout: a server error reply (55P03), nothing left in flight.
    let gate = Arc::new(Gate::default());
    let holder = Arc::new(harness_with_gate(&gate).await);
    let contended = Batch::new(env, vec![Event::new(&event_id("contended"))]);
    let held = {
        let (holder, contended) = (Arc::clone(&holder), contended.clone());
        tokio::spawn(async move { write_now(&holder, &contended).await })
    };
    gate.entered().await;
    let error = engine_error(write_now(&harness, &contended).await);
    gate.release();
    assert_eq!(
        error,
        EngineError::KeyLockTimeout {
            business_keys: false
        }
    );
    assert_eq!(
        outcomes(held.await.expect("join")).0,
        vec![Outcome::Accepted]
    );
    let last = Batch::new(env, vec![Event::new(&event_id("after"))]);
    assert_eq!(
        outcomes(write_now(&harness, &last).await).0,
        vec![Outcome::Accepted]
    );
    let seen = pids(&trace);
    assert!(
        seen.len() >= 4 && seen.iter().all(|pid| *pid == seen[0]),
        "one backend served every request: {seen:?}"
    );
    assert_eq!(
        (
            harness.engine.discarded_connections(),
            harness.proxy.connections()
        ),
        (0, 1)
    );
}

async fn harness_with_gate(gate: &Arc<Gate>) -> Harness {
    harness(
        1,
        production(),
        TestHooks {
            before_commit: Some(Arc::clone(gate)),
            ..TestHooks::default()
        },
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn session_invariant_refusal_closes_the_connection() {
    let admin = admin().await;
    // A role default that breaks the writer contract (jit must be off) lives
    // as long as a session opened under it: such a session is never reused.
    exec(&admin, "ALTER ROLE ingest_writer SET jit = on")
        .await
        .expect("break jit");
    let (hooks, trace) = traced();
    let harness = harness(1, production(), hooks).await;
    let batch = Batch::new(environment(), vec![Event::new(&event_id("jit"))]);
    let drifted = write_now(&harness, &batch).await;
    exec(&admin, "ALTER ROLE ingest_writer SET jit = off")
        .await
        .expect("restore jit");
    assert_eq!(engine_error(drifted), EngineError::SessionInvariant("jit"));
    assert_eq!(
        harness.engine.discarded_connections(),
        1,
        "the drifted session is closed"
    );
    // After the role is fixed the next request runs on a new connection.
    assert_eq!(
        outcomes(write_now(&harness, &batch).await).0,
        vec![Outcome::Accepted]
    );
    let seen = pids(&trace);
    assert_eq!(seen.len(), 2);
    assert_ne!(seen[0], seen[1], "a new backend after the close");
    assert_eq!(
        (
            harness.engine.discarded_connections(),
            harness.proxy.connections()
        ),
        (1, 2)
    );
    await_backend_gone(&admin, seen[0]).await;
}
