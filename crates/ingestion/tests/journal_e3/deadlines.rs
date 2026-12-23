//! Monotonic BEGIN ≤ 2 s / ACK ≤ 25 s, active transaction ≤ 8 s and the
//! LOCAL statement_timeout 5 s → 0 before COMMIT, on actual sessions.
use crate::support::{
    Batch, Event, Outcome, Standby, admin, await_activity, await_sync_standby, count_events,
    engine_error, environment, event_id, exec, harness, ingest_connection, outcomes, production,
    sqlstate, write, write_now,
};
use metrilark_ingestion::journal_pg::{
    AfterLocks, Deadlines, EngineError, Persistence, Reason, Step, TestHooks,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

fn statements(trace: &Arc<Mutex<Vec<Step>>>) -> Vec<Step> {
    trace.lock().expect("trace").clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn begin_deadline_two_seconds_from_body() {
    let admin = admin().await;
    let trace = Arc::new(Mutex::new(Vec::new()));
    let harness = harness(
        1,
        production(),
        TestHooks {
            trace: Some(Arc::clone(&trace)),
            ..TestHooks::default()
        },
    )
    .await;
    let env = environment();
    // Warm the pool so the boundary measures BEGIN, not TCP setup.
    outcomes(
        write_now(
            &harness,
            &Batch::new(env, vec![Event::new(&event_id("warm"))]),
        )
        .await,
    );
    let before = statements(&trace).len();
    let late = event_id("late");
    let body = Instant::now() - Duration::from_millis(2050);
    let error =
        engine_error(write(&harness, &Batch::new(env, vec![Event::new(&late)]), body).await);
    assert_eq!(error, EngineError::BeginDeadline);
    assert_eq!(
        (error.disposition().reason, error.disposition().persistence),
        (Reason::BeginDeadline, Persistence::NotWritten)
    );
    assert_eq!(
        statements(&trace).len(),
        before,
        "no statement (not even BEGIN) after 2 s"
    );
    assert_eq!(
        harness.engine.discarded_connections(),
        0,
        "an unused idle connection returns to the pool"
    );
    assert_eq!(count_events(&admin, &late).await, 0);
    let in_time = event_id("intime");
    let body = Instant::now() - Duration::from_millis(1800);
    let (result, _) =
        outcomes(write(&harness, &Batch::new(env, vec![Event::new(&in_time)]), body).await);
    assert_eq!(
        result,
        vec![Outcome::Accepted],
        "BEGIN within 2 s of the body proceeds"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn transaction_eight_seconds_role_and_engine_guard() {
    // Role transaction_timeout 8 s on an actual session (no client involvement).
    let mut ingest = ingest_connection().await;
    exec(&mut ingest, "BEGIN").await.expect("begin");
    let started = Instant::now();
    let error = exec(&mut ingest, "SELECT pg_sleep(9)")
        .await
        .expect_err("transaction_timeout");
    let elapsed = started.elapsed();
    assert_eq!(sqlstate(&error), "25P04", "{error}");
    assert!(
        (Duration::from_millis(7500)..Duration::from_millis(9000)).contains(&elapsed),
        "{elapsed:?}"
    );
    // The engine bound of the active transaction (shortened to 1 s here; the
    // product value 8 s is pinned by the unit tests) stops before COMMIT.
    let stall: AfterLocks = Arc::new(|_| Box::pin(tokio::time::sleep(Duration::from_millis(1200))));
    let deadlines = Deadlines::for_tests(
        Duration::from_secs(2),
        Duration::from_secs(25),
        Duration::from_secs(1),
        Duration::from_secs(2),
    );
    let harness = harness(
        1,
        deadlines,
        TestHooks {
            after_locks: Some(stall),
            ..TestHooks::default()
        },
    )
    .await;
    let id = event_id("txbound");
    let error =
        engine_error(write_now(&harness, &Batch::new(environment(), vec![Event::new(&id)])).await);
    assert_eq!(error, EngineError::TransactionDeadline);
    assert_eq!(
        (error.disposition().reason, error.disposition().persistence),
        (Reason::RoleTimeout, Persistence::NotWritten)
    );
    // The bound was hit between statements (nothing in flight): ROLLBACK, kept.
    assert_eq!(harness.engine.discarded_connections(), 0);
    assert_eq!(count_events(&admin().await, &id).await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn local_statement_timeout_five_then_zero_before_commit() {
    let trace = Arc::new(Mutex::new(Vec::new()));
    let harness = harness(
        1,
        production(),
        TestHooks {
            trace: Some(Arc::clone(&trace)),
            ..TestHooks::default()
        },
    )
    .await;
    outcomes(
        write_now(
            &harness,
            &Batch::new(environment(), vec![Event::new(&event_id("local"))]),
        )
        .await,
    );
    let steps = statements(&trace);
    let position = |step: &Step| {
        steps
            .iter()
            .position(|s| s == step)
            .unwrap_or_else(|| panic!("{step:?} missing in {steps:?}"))
    };
    let five = position(&Step::Setting("statement_timeout", "5s".into()));
    let zero = position(&Step::Setting(
        "statement_timeout_before_commit",
        "0".into(),
    ));
    let lock = position(&Step::Statement("lock_keys"));
    let commit = position(&Step::Statement("commit"));
    assert!(
        five < lock && zero + 1 == commit,
        "5 s before the first data statement, 0 immediately before COMMIT: {steps:?}"
    );
    // The LOCAL 5 s bound is real on an actual session whose role default is 0.
    let mut ingest = ingest_connection().await;
    exec(&mut ingest, "BEGIN").await.expect("begin");
    exec(
        &mut ingest,
        "SELECT pg_catalog.set_config('statement_timeout', '5s', true)",
    )
    .await
    .expect("local 5s");
    let started = Instant::now();
    let error = exec(&mut ingest, "SELECT pg_sleep(6)")
        .await
        .expect_err("statement_timeout");
    assert_eq!(sqlstate(&error), "57014");
    assert!(
        (Duration::from_millis(4800)..Duration::from_millis(5800)).contains(&started.elapsed())
    );
    exec(&mut ingest, "ROLLBACK").await.expect("rollback");
    let role_default: String = sqlx::query_scalar("SELECT current_setting('statement_timeout')")
        .fetch_one(&mut ingest)
        .await
        .expect("show");
    assert_eq!(role_default, "0", "LOCAL settings end with the transaction");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn ack_deadline_with_stopped_standby_discards_late_commit_not_acked() {
    let admin = admin().await;
    // ACK bound shortened to 3 s (product 25 s is pinned by the unit tests).
    let deadlines = Deadlines::for_tests(
        Duration::from_secs(2),
        Duration::from_secs(3),
        Duration::from_secs(8),
        Duration::from_secs(2),
    );
    let harness = harness(1, deadlines, TestHooks::default()).await;
    let batch = Batch::new(environment(), vec![Event::new(&event_id("late"))]);
    let id = batch.events[0].id.clone();
    let mut standby = Standby::stop();
    let started = Instant::now();
    let error = engine_error(write_now(&harness, &batch).await);
    let elapsed = started.elapsed();
    assert_eq!(
        error,
        EngineError::AckDeadline {
            persistence: Persistence::Unknown
        }
    );
    assert!(
        (Duration::from_millis(2500)..Duration::from_secs(5)).contains(&elapsed),
        "{elapsed:?}"
    );
    assert_eq!(
        harness.engine.discarded_connections(),
        1,
        "connection discarded, never reused"
    );
    // Without a guard the backend keeps waiting for SyncRep: nothing to ACK.
    let pid = await_activity(&admin, "wait_event = 'SyncRep'").await;
    assert_eq!(
        count_events(&admin, &id).await,
        0,
        "not visible before the standby flush"
    );
    standby.resume();
    await_sync_standby(&admin).await;
    crate::support::await_backend_gone(&admin, pid).await;
    assert_eq!(
        count_events(&admin, &id).await,
        1,
        "the late COMMIT exists but was never acknowledged"
    );
    let retry = harness_retry().await;
    let (result, _) = outcomes(write_now(&retry, &batch).await);
    assert!(
        matches!(
            result.as_slice(),
            [Outcome::Duplicate {
                business: false,
                ..
            }]
        ),
        "{result:?}"
    );
    assert_eq!(count_events(&admin, &id).await, 1);
}

async fn harness_retry() -> crate::support::Harness {
    harness(1, production(), TestHooks::default()).await
}
