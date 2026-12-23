use super::*;
use super::{fake::*, test_support::*};
use chrono::Duration as UtcDuration;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn begin_and_ack_boundaries_use_original_monotonic_body_clock() {
    for (elapsed, expected) in [(2000, true), (2001, false)] {
        let writer = journal();
        let input = request(&[event("begin", instant(), None)], &writer);
        writer
            .clocks
            .advance_monotonic(Duration::from_millis(elapsed));
        assert_eq!(writer.write(input).await.is_ok(), expected);
        assert_eq!(writer.snapshot().records.len(), usize::from(expected));
    }
    for (elapsed, expected) in [(24999, true), (25000, false)] {
        let writer = Arc::new(journal());
        let gate = Arc::new(Gate::default());
        writer.fault_next(Fault {
            before_commit: Some(gate.clone()),
            ..Fault::default()
        });
        let input = request(&[event("ack", instant(), None)], &writer);
        let task = tokio::spawn({
            let writer = writer.clone();
            async move { writer.write(input).await }
        });
        gate.entered().await;
        writer
            .clocks
            .advance_monotonic(Duration::from_millis(elapsed));
        writer.clocks.set_utc(instant() + UtcDuration::days(10));
        gate.release();
        assert_eq!(task.await.expect("task").is_ok(), expected);
        assert_eq!(writer.snapshot().records[0].accepted_at, instant());
        assert_eq!(writer.snapshot().acknowledgements, usize::from(expected));
    }
}
#[tokio::test]
async fn unknown_commit_both_outcomes_and_late_commit_never_ack() {
    for persisted in [false, true] {
        let writer = journal();
        let event = event("unknown", instant(), None);
        writer.fault_next(Fault {
            unknown_commit: Some(persisted),
            ..Fault::default()
        });
        assert!(matches!(
            writer
                .write(request(std::slice::from_ref(&event), &writer))
                .await,
            Err(WriteError::Unavailable {
                reason: UnavailableReason::CommitUnknown,
                persistence: Persistence::Unknown,
                ..
            })
        ));
        assert_eq!(writer.snapshot().discarded_connections, 1);
        let retry = outcome(
            writer
                .write(request(&[event], &writer))
                .await
                .expect("retry"),
        );
        assert_eq!(duplicate(&retry), persisted);
        assert_eq!(writer.snapshot().records.len(), 1);
    }
}
#[tokio::test]
async fn late_commit_is_released_after_503_without_an_ack_path() {
    let writer = journal();
    let event = event("late", instant(), None);
    writer.fault_next(Fault {
        late_commit: true,
        ..Fault::default()
    });
    assert!(
        writer
            .write(request(std::slice::from_ref(&event), &writer))
            .await
            .is_err()
    );
    assert_eq!(writer.snapshot().acknowledgements, 0);
    assert!(matches!(
        writer
            .write(request(std::slice::from_ref(&event), &writer))
            .await,
        Err(WriteError::Unavailable {
            reason: UnavailableReason::EventIdRace,
            ..
        })
    ));
    writer.finish_late_commits().await;
    assert_eq!(writer.snapshot().acknowledgements, 0);
    assert!(duplicate(&outcome(
        writer
            .write(request(&[event], &writer))
            .await
            .expect("retry")
    )));
}
#[tokio::test]
async fn no_insert_barrier_is_only_skipped_in_published_degradation() {
    let writer = journal();
    let event = event("barrier", instant(), None);
    writer
        .write(request(std::slice::from_ref(&event), &writer))
        .await
        .expect("initial");
    writer.fault_next(Fault {
        replica_barrier: true,
        ..Fault::default()
    });
    assert!(matches!(
        writer
            .write(request(std::slice::from_ref(&event), &writer))
            .await,
        Err(WriteError::Unavailable {
            reason: UnavailableReason::LsnBarrier,
            ..
        })
    ));
    assert_eq!(writer.snapshot().replica_barriers, 1);
    let context = context();
    let degraded = IngestContext {
        budgets: BudgetSnapshot {
            durability: DurabilityMode::PublishedDegraded,
            ..context.budgets
        },
        ..context
    };
    writer.fault_next(Fault {
        replica_barrier: true,
        ..Fault::default()
    });
    assert!(duplicate(&outcome(
        writer
            .write(input(
                &[event],
                crate::SourceClass::TrustedServer,
                degraded,
                writer.clocks.monotonic()
            ))
            .await
            .expect("published")
    )));
    assert_eq!(writer.snapshot().replica_barriers, 1);
}
#[tokio::test]
async fn two_concurrent_same_events_observe_one_atomic_acceptance() {
    let writer = Arc::new(journal());
    let gate = Arc::new(Gate::default());
    writer.fault_next(Fault {
        before_commit: Some(gate.clone()),
        ..Fault::default()
    });
    let first = request(&[event("concurrent", instant(), None)], &writer);
    let second = first.clone();
    let task = tokio::spawn({
        let writer = writer.clone();
        async move { writer.write(first).await }
    });
    gate.entered().await;
    let retry = tokio::spawn({
        let writer = writer.clone();
        async move { writer.write(second).await }
    });
    gate.release();
    assert!(accepted(&outcome(
        task.await.expect("task").expect("first")
    )));
    assert!(duplicate(&outcome(
        retry.await.expect("task").expect("second")
    )));
    assert_eq!(writer.snapshot().records.len(), 1);
}
#[tokio::test]
async fn future_cancellation_discards_and_cannot_ack_later() {
    let writer = Arc::new(journal());
    let gate = Arc::new(Gate::default());
    writer.fault_next(Fault {
        before_commit: Some(gate.clone()),
        ..Fault::default()
    });
    let input = request(&[event("cancelled", instant(), None)], &writer);
    let task = tokio::spawn({
        let writer = writer.clone();
        async move { writer.write(input).await }
    });
    gate.entered().await;
    task.abort();
    assert!(task.await.expect_err("cancelled").is_cancelled());
    gate.release();
    assert_eq!(writer.snapshot().discarded_connections, 1);
    assert_eq!(writer.snapshot().acknowledgements, 0);
    assert!(writer.snapshot().records.is_empty());
}
#[tokio::test]
async fn primary_utc_is_sampled_before_waiting_for_locks() {
    let writer = Arc::new(journal());
    let gate = Arc::new(Gate::default());
    writer.fault_next(Fault {
        before_locks: Some(gate.clone()),
        ..Fault::default()
    });
    let input = request(&[event("pre-lock", instant(), None)], &writer);
    let task = tokio::spawn({
        let writer = writer.clone();
        async move { writer.write(input).await }
    });
    gate.entered().await;
    writer.clocks.set_utc(instant() + UtcDuration::days(1));
    gate.release();
    assert!(accepted(&outcome(
        task.await.expect("task").expect("write")
    )));
    assert_eq!(writer.snapshot().records[0].accepted_at, instant());
}
#[tokio::test]
async fn controlled_lock_timeout_cannot_persist() {
    let writer = Arc::new(journal());
    let gate = Arc::new(Gate::default());
    writer.fault_next(Fault {
        before_locks: Some(gate.clone()),
        ..Fault::default()
    });
    let input = request(&[event("lock-timeout", instant(), None)], &writer);
    let task = tokio::spawn({
        let writer = writer.clone();
        async move { writer.write(input).await }
    });
    gate.entered().await;
    writer.clocks.advance_monotonic(Duration::from_millis(2001));
    gate.release();
    assert!(matches!(
        task.await.expect("task"),
        Err(WriteError::Unavailable {
            reason: UnavailableReason::EventIdRace,
            persistence: Persistence::NotWritten,
            ..
        })
    ));
    assert!(writer.snapshot().records.is_empty());
}
#[tokio::test]
async fn cancellation_after_commit_discards_but_retry_is_duplicate() {
    let writer = Arc::new(journal());
    let gate = Arc::new(Gate::default());
    writer.fault_next(Fault {
        before_ack: Some(gate.clone()),
        ..Fault::default()
    });
    let event = event("persisted-cancel", instant(), None);
    let input = request(std::slice::from_ref(&event), &writer);
    let task = tokio::spawn({
        let writer = writer.clone();
        async move { writer.write(input).await }
    });
    gate.entered().await;
    task.abort();
    assert!(task.await.expect_err("cancelled").is_cancelled());
    gate.release();
    assert_eq!(writer.snapshot().discarded_connections, 1);
    assert_eq!(writer.snapshot().acknowledgements, 0);
    assert_eq!(writer.snapshot().records.len(), 1);
    assert!(duplicate(&outcome(
        writer
            .write(request(&[event], &writer))
            .await
            .expect("retry")
    )));
}
