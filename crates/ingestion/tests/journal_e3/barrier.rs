//! No-insert responses and the standby flush LSN barrier (ADR-0001 §7).
use crate::support::{
    Batch, Event, Outcome, Standby, admin, await_activity, await_sync_standby, count_events,
    engine_error, environment, event_id, harness, outcomes, production, write_now,
};
use metrilark_ingestion::journal_pg::{
    EngineError, Persistence, Reason, RetryClass, Step, TestHooks,
};
use sqlx::PgPool;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

/// ADR scenario: the original commits locally but the standby (paused) has
/// not flushed it; the reaper terminates the waiting backend, so the row is
/// visible without the replica. Returns the duplicate batch.
async fn original_visible_without_replica(admin: &PgPool) -> Batch {
    let batch = Batch::new(environment(), vec![Event::new(&event_id("orphan"))]);
    let original = harness(1, production(), TestHooks::default()).await;
    let writer = Arc::new(original);
    let task = {
        let (writer, batch) = (Arc::clone(&writer), batch.clone());
        tokio::spawn(async move { write_now(&writer, &batch).await })
    };
    let pid = await_activity(admin, "wait_event = 'SyncRep'").await;
    let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .fetch_one(admin)
        .await
        .expect("reaper");
    assert!(terminated);
    assert_eq!(
        engine_error(task.await.expect("join")),
        EngineError::CommitUnknown,
        "EOF during SyncRep is never an ACK"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while count_events(admin, &batch.events[0].id).await != 1 {
        assert!(
            Instant::now() < deadline,
            "terminated SyncRep commit becomes visible locally"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    batch
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn no_insert_response_waits_for_standby_flush_barrier() {
    let admin = admin().await;
    let trace = Arc::new(Mutex::new(Vec::new()));
    let harness = Arc::new(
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
    // Healthy standby: a duplicate response passes the barrier.
    let healthy = Batch::new(environment(), vec![Event::new(&event_id("healthy"))]);
    assert_eq!(
        outcomes(write_now(&harness, &healthy).await).0,
        vec![Outcome::Accepted]
    );
    assert!(matches!(
        outcomes(write_now(&harness, &healthy).await).0.as_slice(),
        [Outcome::Duplicate { .. }]
    ));
    let mut standby = Standby::pause();
    let duplicate = original_visible_without_replica(&admin).await;
    let started = Instant::now();
    let task = {
        let (harness, duplicate) = (Arc::clone(&harness), duplicate.clone());
        tokio::spawn(async move { write_now(&harness, &duplicate).await })
    };
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        !task.is_finished(),
        "the duplicate response waits for the standby flush"
    );
    standby.resume();
    let (result, _) = outcomes(task.await.expect("join"));
    assert!(started.elapsed() >= Duration::from_millis(600));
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
    let polls = trace
        .lock()
        .expect("trace")
        .iter()
        .filter(|step| **step == Step::Statement("standby_flush_lsn"))
        .count();
    assert!(
        polls > 10,
        "barrier polled the standby flush LSN ({polls} polls)"
    );
    await_sync_standby(&admin).await;
    assert_eq!(count_events(&admin, &duplicate.events[0].id).await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn barrier_timeout_and_null_standby_lsn_close_the_response() {
    let admin = admin().await;
    let harness = harness(1, production(), TestHooks::default()).await;
    // Barrier timeout: the paused standby never reaches L within 2 s.
    let mut standby = Standby::pause();
    let duplicate = original_visible_without_replica(&admin).await;
    let started = Instant::now();
    let error = engine_error(write_now(&harness, &duplicate).await);
    let elapsed = started.elapsed();
    standby.resume();
    assert_eq!(
        error,
        EngineError::LsnBarrier {
            persistence: Persistence::NotWritten
        }
    );
    assert!(
        (Duration::from_millis(1900)..Duration::from_millis(3000)).contains(&elapsed),
        "{elapsed:?}"
    );
    let disposition = error.disposition();
    assert_eq!(
        (disposition.reason, disposition.persistence),
        (Reason::LsnBarrier, Persistence::NotWritten)
    );
    assert_eq!(
        disposition.reason.class(),
        RetryClass::Race,
        "Retry-After: 1"
    );
    await_sync_standby(&admin).await;
    // NULL standby LSN: no synchronous standby streams; the response closes at once.
    let stored = Batch::new(environment(), vec![Event::new(&event_id("nullsrc"))]);
    assert_eq!(
        outcomes(write_now(&harness, &stored).await).0,
        vec![Outcome::Accepted]
    );
    let mut stopped = Standby::stop();
    let started = Instant::now();
    let error = engine_error(write_now(&harness, &stored).await);
    let elapsed = started.elapsed();
    stopped.resume();
    assert_eq!(
        error,
        EngineError::StandbyLsnUnavailable {
            persistence: Persistence::NotWritten
        }
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "NULL closes without waiting: {elapsed:?}"
    );
    assert_eq!(error.disposition().reason, Reason::ReplicaWait);
    // Both ended between polls with nothing in flight: the connection is reused.
    assert_eq!(
        (
            harness.engine.discarded_connections(),
            harness.proxy.connections()
        ),
        (0, 1)
    );
    await_sync_standby(&admin).await;
}
