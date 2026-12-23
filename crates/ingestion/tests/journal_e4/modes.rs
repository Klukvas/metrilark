//! Healthy, lost and cleared standby; the published mode and the barrier.
use crate::fixture::{
    Build, Guard, Scaled, await_log_len, failure, log_rows, parameter, publish, reset,
    syncrep_waiters, write_skip,
};
use crate::support::{
    Batch, Event, Outcome, Standby, adapter, await_activity, await_sync_standby, count_events,
    environment, event_id, harness, production, write_now, write_reference,
};
use metrilark_ingestion::journal_pg::{
    AckDurability, Deadlines, EngineError, Persistence, Step, TestHooks,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

/// Counted by the product writer for every ACK under a published degradation.
const DEGRADED_ACKS: &str = "ingest_degraded_ack_total";

fn single(label: &str) -> Batch {
    Batch::new(environment(), vec![Event::new(&event_id(label))])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn healthy_standby_keeps_synchronous_mode_and_acks_after_the_barrier() {
    let admin = reset().await;
    let guard = Guard::on_primary(Build::Plain, Scaled::default()).await;
    assert!(
        guard
            .await_event("journal_guard_reconciled", Duration::ZERO)
            .await
            .contains("\"guard_decision\":\"synchronous\"")
    );
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert!(guard.events("journal_guard_degraded").is_empty());
    assert_eq!(log_rows(&admin).await, vec![]);
    assert_eq!(parameter(&admin).await, "journal_standby");
    let fresh: bool = sqlx::query_scalar("SELECT clock_timestamp() - at < interval '5 seconds' AND free_bytes > 0 FROM journal.guard_disk")
        .fetch_one(&admin)
        .await
        .expect("guard_disk heartbeat");
    assert!(fresh, "heartbeat at most 5 s old");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let hooks = TestHooks {
        trace: Some(Arc::clone(&trace)),
        ..TestHooks::default()
    };
    let writer = harness(1, production(), hooks).await;
    let done = write_skip(&writer, &single("healthy")).await.expect("ACK");
    assert_eq!(
        (done.records_inserted, done.durability),
        (1, AckDurability::StandbyFlushed)
    );
    let steps = trace.lock().expect("trace").clone();
    let commit = steps.iter().position(|s| *s == Step::Statement("commit"));
    let polled = steps
        .iter()
        .position(|s| *s == Step::Statement("standby_flush_lsn"));
    assert!(
        commit.is_some() && polled > commit,
        "barrier after the insert COMMIT: {steps:?}"
    );
    let (status, lines) = guard.stop().await;
    assert!(status.success(), "{lines:?}");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("\"guard_signal\":\"SIGTERM\""))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn lost_standby_degrades_within_ten_seconds_and_publication_skips_the_barrier() {
    adapter::record_counters();
    let degraded_acks = adapter::counted(DEGRADED_ACKS);
    let admin = reset().await;
    let guard = Guard::on_primary(Build::Plain, Scaled::default()).await;
    let writer = Arc::new(harness(2, production(), TestHooks::default()).await);
    let mut standby = Standby::stop();
    let lost = Instant::now();
    let waiting = single("released");
    let task = {
        let (writer, batch) = (Arc::clone(&writer), waiting.clone());
        tokio::spawn(async move { write_skip(&writer, &batch).await })
    };
    await_activity(&admin, "wait_event = 'SyncRep'").await;
    let line = guard
        .await_event("journal_guard_degraded", Duration::from_secs(14))
        .await;
    let entered = lost.elapsed();
    assert!(
        entered <= Duration::from_secs(12),
        "10 s + one tick: {entered:?}"
    );
    let rows = await_log_len(&admin, 1, Duration::from_secs(1)).await;
    assert_eq!(
        (rows.len(), rows[0].mode.as_str()),
        (1, "degraded"),
        "{line}"
    );
    assert!(
        rows[0].from_lsn.is_some(),
        "from_lsn: last observed sync flush"
    );
    crate::fixture::await_parameter(&admin, "").await;
    // The waiting COMMIT is released; before publication the barrier closes it.
    let released = failure(task.await.expect("join"));
    assert_eq!(
        released,
        EngineError::StandbyLsnUnavailable {
            persistence: Persistence::CommittedWithoutAck
        }
    );
    assert_eq!(
        count_events(&admin, &waiting.events[0].id).await,
        1,
        "the row stays"
    );
    let retry = failure(write_skip(&writer, &waiting).await);
    assert_eq!(
        retry,
        EngineError::StandbyLsnUnavailable {
            persistence: Persistence::NotWritten
        }
    );
    assert_eq!(
        adapter::counted(DEGRADED_ACKS),
        degraded_acks,
        "a closed response is no degraded ACK"
    );
    // Published by the (stub) sampler: ACK with one copy, inserts and duplicates.
    publish(&admin, "degraded", 0).await;
    let duplicate = write_skip(&writer, &waiting).await.expect("duplicate ACK");
    assert!(matches!(
        duplicate.output.as_slice(),
        [Outcome::Duplicate { .. }]
    ));
    assert_eq!(duplicate.durability, AckDurability::PublishedDegraded);
    let fresh = write_skip(&writer, &single("published"))
        .await
        .expect("insert ACK");
    assert_eq!(
        (fresh.records_inserted, fresh.durability),
        (1, AckDurability::PublishedDegraded)
    );
    if adapter::enabled() {
        assert_eq!(
            adapter::counted(DEGRADED_ACKS),
            degraded_acks + 2,
            "the product writer counts both one-copy ACKs"
        );
    }
    // A caller that does not allow the skip keeps the barrier anyway. The
    // product writer always allows it, so this is the engine in both runs.
    let required = failure(write_reference(&writer, &single("required"), Instant::now()).await);
    assert_eq!(
        required,
        EngineError::StandbyLsnUnavailable {
            persistence: Persistence::CommittedWithoutAck
        }
    );
    standby.resume();
    drop(guard);
    reset().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn stale_or_synchronous_snapshot_keeps_the_barrier() {
    let admin = reset().await;
    let guard = Guard::on_primary(Build::Plain, Scaled::default()).await;
    let writer = harness(1, production(), TestHooks::default()).await;
    let mut standby = Standby::stop();
    guard
        .await_event("journal_guard_degraded", Duration::from_secs(14))
        .await;
    crate::fixture::await_parameter(&admin, "").await;
    for (mode, age) in [("degraded", 31), ("synchronous", 0), ("degraded", -5)] {
        publish(&admin, mode, age).await;
        let error = failure(write_skip(&writer, &single("stale")).await);
        assert_eq!(
            error,
            EngineError::StandbyLsnUnavailable {
                persistence: Persistence::CommittedWithoutAck
            },
            "{mode} written {age} s ago"
        );
    }
    publish(&admin, "degraded", 29).await;
    let done = write_skip(&writer, &single("fresh")).await.expect("ACK");
    assert_eq!(
        done.durability,
        AckDurability::PublishedDegraded,
        "29 s is still fresh"
    );
    standby.resume();
    drop(guard);
    reset().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn cleared_parameter_without_publication_gives_no_single_node_ack() {
    let admin = reset().await;
    // No guard: an operator clears the parameter and publishes nothing.
    crate::fixture::set_standby_names(&admin, "").await;
    let writer = harness(1, production(), TestHooks::default()).await;
    let batch = single("cleared");
    let started = Instant::now();
    let error = failure(write_skip(&writer, &batch).await);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "COMMIT did not wait"
    );
    assert_eq!(
        error,
        EngineError::StandbyLsnUnavailable {
            persistence: Persistence::CommittedWithoutAck
        }
    );
    assert_eq!(count_events(&admin, &batch.events[0].id).await, 1);
    let retry = failure(write_now(&writer, &batch).await);
    assert_eq!(
        retry,
        EngineError::StandbyLsnUnavailable {
            persistence: Persistence::NotWritten
        }
    );
    assert_eq!(
        writer.engine.discarded_connections(),
        0,
        "idle after COMMIT: released"
    );
    reset().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn stopped_guard_never_degrades_and_timeouts_do_not_bound_syncrep() {
    let admin = reset().await;
    let guard = Guard::on_primary(Build::Plain, Scaled::default()).await;
    let (status, _) = guard.stop().await;
    assert!(status.success());
    // Healthy standby: intake as usual.
    let writer = harness(1, production(), TestHooks::default()).await;
    let ok = write_skip(&writer, &single("stopped")).await.expect("ACK");
    assert_eq!(ok.durability, AckDurability::StandbyFlushed);
    // Lost standby: COMMIT hangs, the engine answers 503 at its deadline.
    let short = Deadlines::for_tests(
        Duration::from_secs(2),
        Duration::from_secs(3),
        Duration::from_secs(8),
        Duration::from_secs(2),
    );
    let late = harness(1, short, TestHooks::default()).await;
    let batch = single("hanging");
    let mut standby = Standby::stop();
    let error = failure(write_skip(&late, &batch).await);
    assert_eq!(
        error,
        EngineError::AckDeadline {
            persistence: Persistence::Unknown
        }
    );
    assert_eq!(late.engine.discarded_connections(), 1);
    let pid = await_activity(&admin, "wait_event = 'SyncRep'").await;
    // Past the 10 s entry and the role's 8 s transaction_timeout: still waiting.
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert!(crate::support::backend_alive(&admin, pid).await);
    assert_eq!(syncrep_waiters(&admin).await, 1, "no bound on SyncRep");
    assert_eq!(
        (parameter(&admin).await, log_rows(&admin).await),
        ("journal_standby".into(), vec![])
    );
    assert_eq!(count_events(&admin, &batch.events[0].id).await, 0);
    standby.resume();
    await_sync_standby(&admin).await;
    crate::support::await_backend_gone(&admin, pid).await;
    assert_eq!(
        count_events(&admin, &batch.events[0].id).await,
        1,
        "late COMMIT, never ACK"
    );
    let retry = write_skip(&writer, &batch).await.expect("duplicate");
    assert!(matches!(
        retry.output.as_slice(),
        [Outcome::Duplicate { .. }]
    ));
}
