//! D7 (8) on the E4 stand: the real guard degrades after the standby is
//! lost, the sampler carries `mode = 'degraded'` from `durability_log` into
//! the snapshot, a writer that allows it skips the barrier while `written_at`
//! is at most 30 s old, and a stopped sampler brings the barrier back.
use crate::e4::{Build, Guard, Scaled, failure, write_skip};
use crate::fixture::{eventually, global, now, reset, written_at};
use crate::sampler::Sampler;
use crate::support::{Batch, Event, Standby, environment, event_id, harness, production};
use metrilark_ingestion::journal_pg::{AckDurability, EngineError, TestHooks};
use std::time::Duration;

fn single(label: &str) -> Batch {
    Batch::new(environment(), vec![Event::new(&event_id(label))])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn degraded_mode_is_carried_and_a_stopped_sampler_restores_the_barrier() {
    let admin = reset().await;
    let guard = Guard::on_primary(Build::Plain, Scaled::default()).await;
    let sampler = Sampler::plain("e6-modes");
    eventually("synchronous published", Duration::from_secs(10), || async {
        written_at(&admin).await.is_some() && global(&admin).await.mode == "synchronous"
    })
    .await;
    let writer = harness(2, production(), TestHooks::default()).await;
    let healthy = write_skip(&writer, &single("e6-sync")).await.expect("ACK");
    assert_eq!(healthy.durability, AckDurability::StandbyFlushed);
    let mut standby = Standby::stop();
    guard
        .await_event("journal_guard_degraded", Duration::from_secs(14))
        .await;
    eventually("degraded published", Duration::from_secs(10), || async {
        global(&admin).await.mode == "degraded"
    })
    .await;
    let skipped = write_skip(&writer, &single("e6-degraded"))
        .await
        .expect("ACK");
    assert_eq!(skipped.durability, AckDurability::PublishedDegraded);
    sampler.stop().await.expect("stop");
    let stopped_at = written_at(&admin).await.expect("last snapshot");
    // Still within 30 s of the last cycle: the skip stays allowed.
    let early = write_skip(&writer, &single("e6-early")).await.expect("ACK");
    assert_eq!(early.durability, AckDurability::PublishedDegraded);
    eventually(
        "snapshot older than 30 s",
        Duration::from_secs(40),
        || async { now(&admin).await - stopped_at > chrono::Duration::milliseconds(30_500) },
    )
    .await;
    let required = failure(write_skip(&writer, &single("e6-required")).await);
    assert!(
        matches!(required, EngineError::StandbyLsnUnavailable { .. }),
        "the barrier is mandatory again: {required:?}"
    );
    standby.resume();
    guard.kill().await;
    crate::e4::reset().await;
}
