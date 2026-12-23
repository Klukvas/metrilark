//! Sorted key locks: primary timestamp before the wait, one winner per key,
//! insert-if-absent repeats/conflicts and the 2 s key lock timeout.
use crate::support::{
    Batch, Business, Event, Harness, Outcome, Written, admin, await_activity, count_event_keys,
    count_events, engine_error, environment, event_id, harness, outcomes, production, write_now,
};
use chrono::{DateTime, Utc};
use metrilark_ingestion::journal_pg::{
    EngineError, Gate, Persistence, Reason, RetryClass, Step, TestHooks,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio::time::Instant;

fn holding(gate: &Arc<Gate>) -> TestHooks {
    TestHooks {
        before_commit: Some(Arc::clone(gate)),
        ..TestHooks::default()
    }
}

fn spawn_write(harness: Arc<Harness>, batch: Batch) -> JoinHandle<Written> {
    tokio::spawn(async move { write_now(&harness, &batch).await })
}

const ADVISORY_WAIT: &str = "wait_event_type = 'Lock' AND wait_event = 'advisory'";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn lock_keys_samples_received_at_before_waiting() {
    let admin = admin().await;
    let gate = Arc::new(Gate::default());
    let holder = Arc::new(harness(1, production(), holding(&gate)).await);
    let trace = Arc::new(Mutex::new(Vec::new()));
    let waiter = Arc::new(
        harness(
            1,
            production(),
            TestHooks {
                trace: Some(Arc::clone(&trace)),
                ..TestHooks::default()
            },
        )
        .await,
    );
    let batch = Batch::new(environment(), vec![Event::new(&event_id("order"))]);
    let first = spawn_write(holder, batch.clone());
    gate.entered().await;
    let second = spawn_write(waiter, batch);
    await_activity(&admin, ADVISORY_WAIT).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let released_at: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&admin)
        .await
        .expect("now");
    gate.release();
    let (first, first_at) = outcomes(first.await.expect("join"));
    let (second, second_at) = outcomes(second.await.expect("join"));
    assert_eq!(first, vec![Outcome::Accepted]);
    assert_eq!(
        second,
        vec![Outcome::Duplicate {
            accepted_at: first_at,
            business: false
        }]
    );
    // The waiter's primary received_at predates its ≥1 s wait for the lock.
    assert!(
        second_at > first_at && released_at - second_at >= chrono::Duration::milliseconds(950),
        "{second_at} vs release {released_at}"
    );
    let steps = trace.lock().expect("trace").clone();
    let statements: Vec<&str> = steps
        .iter()
        .filter_map(|step| {
            if let Step::Statement(label) = step {
                Some(*label)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        &statements[..4],
        [
            "begin",
            "set_local_statement_timeout",
            "lock_keys",
            "session"
        ],
        "lock_keys is the first data statement"
    );
    let received = steps
        .iter()
        .position(|step| matches!(step, Step::ReceivedAt(at) if *at == second_at));
    let lookup = steps
        .iter()
        .position(|step| *step == Step::Statement("event_lookup"));
    assert!(
        received.is_some() && received < lookup,
        "lookup runs after the locks: {steps:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn concurrent_same_key_inserts_exactly_once() {
    let admin = admin().await;
    let shared = Arc::new(harness(8, production(), TestHooks::default()).await);
    let id = event_id("race");
    let batch = Batch::new(environment(), vec![Event::new(&id)]);
    let tasks: Vec<_> = (0..8)
        .map(|_| spawn_write(Arc::clone(&shared), batch.clone()))
        .collect();
    let mut accepted = Vec::new();
    let mut duplicates = Vec::new();
    for task in tasks {
        let (result, received_at) = outcomes(task.await.expect("join"));
        match result.as_slice() {
            [Outcome::Accepted] => accepted.push(received_at),
            [
                Outcome::Duplicate {
                    accepted_at,
                    business: false,
                },
            ] => duplicates.push(*accepted_at),
            other => panic!("unexpected outcome {other:?}"),
        }
    }
    assert_eq!(accepted.len(), 1, "exactly one winner");
    assert!(
        duplicates.iter().all(|at| *at == accepted[0]),
        "losers see the winner under the lock"
    );
    assert_eq!(
        (
            count_events(&admin, &id).await,
            count_event_keys(&admin, &id).await
        ),
        (1, 1)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn repeat_duplicate_and_conflict_insert_if_absent() {
    let admin = admin().await;
    let harness = harness(2, production(), TestHooks::default()).await;
    let env = environment();
    let (x, y) = (event_id("repeat"), event_id("fresh"));
    let (first, accepted_at) =
        outcomes(write_now(&harness, &Batch::new(env, vec![Event::new(&x)])).await);
    assert_eq!(first, vec![Outcome::Accepted]);
    let (again, _) = outcomes(write_now(&harness, &Batch::new(env, vec![Event::new(&x)])).await);
    assert_eq!(
        again,
        vec![Outcome::Duplicate {
            accepted_at,
            business: false
        }]
    );
    let changed = Event {
        fp: [0x22; 16],
        ..Event::new(&x)
    };
    let (mixed, _) =
        outcomes(write_now(&harness, &Batch::new(env, vec![changed, Event::new(&y)])).await);
    assert_eq!(mixed, vec![Outcome::Conflict, Outcome::Accepted]);
    assert_eq!(
        (
            count_events(&admin, &x).await,
            count_event_keys(&admin, &x).await
        ),
        (1, 1)
    );
    assert_eq!(
        (
            count_events(&admin, &y).await,
            count_event_keys(&admin, &y).await
        ),
        (1, 1)
    );
}

async fn lock_timeout_case(holder_event: Event, waiter_event: Event, business: bool) {
    let gate = Arc::new(Gate::default());
    let env = environment();
    let holder = Arc::new(harness(1, production(), holding(&gate)).await);
    let waiter = harness(1, production(), TestHooks::default()).await;
    let first = spawn_write(holder, Batch::new(env, vec![holder_event]));
    gate.entered().await;
    let started = Instant::now();
    let error = engine_error(write_now(&waiter, &Batch::new(env, vec![waiter_event])).await);
    let elapsed = started.elapsed();
    gate.release();
    assert_eq!(
        error,
        EngineError::KeyLockTimeout {
            business_keys: business
        }
    );
    assert!(
        (Duration::from_millis(1900)..Duration::from_millis(3500)).contains(&elapsed),
        "lock_timeout 2 s: {elapsed:?}"
    );
    let disposition = error.disposition();
    let reason = if business {
        Reason::BusinessKeyRace
    } else {
        Reason::EventIdRace
    };
    assert_eq!(
        (disposition.reason, disposition.persistence),
        (reason, Persistence::NotWritten)
    );
    assert_eq!(
        (
            disposition.reason.class(),
            disposition.reason.class().base_seconds()
        ),
        (RetryClass::Race, 1),
        "503 Retry-After: 1"
    );
    // A server error reply is a known state: ROLLBACK and reuse, no discard.
    assert_eq!(
        (
            waiter.engine.discarded_connections(),
            waiter.proxy.connections()
        ),
        (0, 1),
        "the refused session is rolled back and kept"
    );
    assert_eq!(
        outcomes(first.await.expect("join")).0,
        vec![Outcome::Accepted]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn lock_timeout_two_seconds_is_race_retry_after_one() {
    let id = event_id("locked");
    lock_timeout_case(Event::new(&id), Event::new(&id), false).await;
    let business = Some(Business {
        name: "purchase".into(),
        tags: vec![(1, [0xd1; 16]), (2, [0xd2; 16])],
    });
    let holder = Event {
        business: business.clone(),
        ..Event::new(&event_id("bkholder"))
    };
    let waiter = Event {
        business,
        ..Event::new(&event_id("bkwaiter"))
    };
    lock_timeout_case(holder, waiter, true).await;
}
