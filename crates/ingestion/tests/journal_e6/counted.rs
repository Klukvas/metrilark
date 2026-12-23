//! Same-cycle counted cut, including confirmed bottom and rollback.
use crate::fixture::{Rows, await_cycle, insert, now, organization, reset, sampler_cursor, settle};
use crate::sampler::{Recorder, Sampler, config};
use metrilark_ingestion::budget_sampler::{Lane, SamplerTestHooks};
use metrilark_ingestion::journal_pg::{BudgetSnapshotReader, Observation};
use sqlx::PgPool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::time::Instant;

async fn cut(admin: &PgPool) -> Option<(i32, Option<String>)> {
    sqlx::query_as("SELECT counted_epoch, counted_txid::text FROM journal.budget_snapshot WHERE scope='global'")
        .fetch_optional(admin).await.expect("published cut")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn counted_cut_and_cursor_publish_atomically_and_refusal_preserves_both() {
    let admin = reset().await;
    let hook = Recorder::default();
    let sampler = Sampler::start(
        config("e6-counted"),
        hook.clone(),
        SamplerTestHooks::default(),
    );
    await_cycle(&admin, Duration::from_secs(20)).await;
    assert_eq!(cut(&admin).await, Some((1, None)), "confirmed bottom");
    hook.refuse.store(true, Ordering::SeqCst);
    let mut rows = Rows::new(organization(1), Lane::Main, 400, now(&admin).await);
    rows.count = 3;
    let last = insert(&admin, &[rows]).await;
    sampler
        .await_event("budget_sampler_step_failed", Duration::from_secs(10))
        .await;
    assert_eq!(sampler_cursor(&admin).await, Some(None));
    assert_eq!(
        cut(&admin).await,
        Some((1, None)),
        "refusal rolls back publication"
    );
    hook.refuse.store(false, Ordering::SeqCst);
    settle(&admin, &last).await;
    assert_eq!(cut(&admin).await, Some((1, Some(last.0.clone()))));
    let mut reader = BudgetSnapshotReader::new(admin.clone());
    reader.refresh().await.expect("snapshot");
    let Observation::Fresh { snapshot, .. } = reader.observe(Instant::now()) else {
        panic!("fresh snapshot");
    };
    let counted = snapshot.counted.expect("known cut");
    assert_eq!(counted.epoch, 1);
    assert_eq!(counted.txid.unwrap().to_string(), last.0);
    assert!(snapshot.quota_epoch_ready);
    sampler.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn counted_txid_keeps_whole_local_transaction_when_limit_splits_its_rows() {
    use crate::sampler::{PRODUCT_AUDIT, configured, entered, fast, gate};
    use metrilark_ingestion::journal_pg::{CountedBoundary, LocalDelta, QuotaCell};
    let admin = reset().await;
    let mut rows = Rows::new(organization(1), Lane::Main, 400, now(&admin).await);
    rows.count = 3;
    let accepted_at = rows.accepted_at;
    let last = insert(&admin, &[rows]).await;
    let delta = LocalDelta::default();
    let cell = QuotaCell {
        organization_id: organization(1),
        env_kind: 1,
        source_class: 1,
        bill_class: 1,
    };
    delta.record(1, last.0.parse().unwrap(), &[cell; 3], accepted_at);
    let gate = gate();
    let sampler = Sampler::start(
        configured("e6-counted-limit", fast(), (2, 1 << 20), PRODUCT_AUDIT),
        Recorder::default(),
        SamplerTestHooks {
            before_commit: Some(gate.clone()),
            ..Default::default()
        },
    );
    entered(&gate, Duration::from_secs(20)).await;
    assert_eq!(
        sampler_cursor(&admin).await,
        Some(None),
        "first page uncommitted"
    );
    gate.release();
    entered(&gate, Duration::from_secs(20)).await;
    let cursor = sampler_cursor(&admin).await.unwrap().unwrap();
    assert_eq!(cursor.0, last.0);
    assert!(cursor.1 < last.1, "LIMIT stopped inside this transaction");
    assert_eq!(cut(&admin).await, Some((1, Some(last.0.clone()))));
    assert_eq!(
        delta
            .uncounted(CountedBoundary {
                epoch: 1,
                txid: Some(last.0.parse().unwrap())
            })
            .unwrap()[&cell],
        3,
        "equal txid retains every row, including the counted prefix"
    );
    crate::sampler::open(&gate);
    sampler.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn committed_delta_precedes_after_commit_cancellation_and_without_ack() {
    use crate::support::{Batch, Event, adapter, event_id, harness};
    use metrilark_ingestion::journal_pg::{
        CountedBoundary, Deadlines, Gate, Persistence, TestHooks,
    };
    use metrilark_ingestion::pg_writer::{EngineTrace, PgJournalWriter};
    use std::sync::Arc;
    use uuid::Uuid;
    let admin = reset().await;
    for cancel in [true, false] {
        let gate = Arc::new(Gate::default());
        let harness = harness(
            1,
            Deadlines::for_tests(
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(4),
                Duration::from_millis(200),
            ),
            TestHooks {
                after_commit: Some(gate.clone()),
                ..Default::default()
            },
        )
        .await;
        let writer = PgJournalWriter::new(harness.engine.clone(), harness.origin);
        let delta = writer.local_delta();
        let batch = Batch::new(
            Uuid::new_v4(),
            vec![Event::new(&event_id(if cancel {
                "delta-cancel"
            } else {
                "delta-without-ack"
            }))],
        );
        let input = adapter::input(&batch, Instant::now());
        let mut task = tokio::spawn(async move { writer.write_traced(input).await });
        tokio::select! {
            outcome = &mut task => panic!("writer finished before after_commit: {outcome:?}"),
            () = crate::sampler::entered(&gate, Duration::from_secs(4)) => {},
        }
        let overlay = delta
            .uncounted(CountedBoundary {
                epoch: 1,
                txid: None,
            })
            .unwrap();
        assert_eq!(
            overlay.values().sum::<i64>(),
            1,
            "recorded before post-COMMIT hook"
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM journal.event WHERE event_id=$1")
            .bind(&batch.events[0].id)
            .fetch_one(&admin)
            .await
            .unwrap();
        assert_eq!(count, 1);
        if cancel {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        } else {
            tokio::time::sleep(Duration::from_secs(4)).await;
            gate.release();
            let traced = task.await.unwrap();
            assert!(matches!(
                traced.engine,
                EngineTrace::Failed(metrilark_ingestion::journal_pg::EngineError::AckDeadline {
                    persistence: Persistence::CommittedWithoutAck
                })
            ));
        }
        assert_eq!(
            delta
                .uncounted(CountedBoundary {
                    epoch: 1,
                    txid: None
                })
                .unwrap()
                .values()
                .sum::<i64>(),
            1
        );
    }
}
