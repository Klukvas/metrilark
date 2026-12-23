//! D7 (9): the start-up recount `processed + Σ(J, Sc] − Σ(Sc, J]` in both
//! directions on live PG (J moved by the `commit_processing` stand-in), a
//! crash in the middle of it, and no snapshot before it.
use crate::fixture::{
    Position, Rows, accepted, eventually, exec_ok, ingest_pool, insert, lanes, now, organization,
    reset, set_accepted, set_journal_cursor, set_processed, settle, terminate_samplers, verdict,
    written_at,
};
use crate::sampler::{Recorder, Sampler, config, entered, gate, open};
use metrilark_ingestion::budget_sampler::{Lane, SamplerEvent, SamplerTestHooks};
use metrilark_ingestion::journal_pg::{BudgetRefusal, BudgetSnapshotReader};
use sqlx::PgPool;
use std::time::Duration;

/// Three committed batches over two organizations and both lanes.
async fn batches(admin: &PgPool) -> Vec<(Vec<Rows>, Position)> {
    let mut out = Vec::new();
    for (n, bytes) in [(1_u8, 1_000_i64), (2, 2_000), (3, 4_000)] {
        let mut main = Rows::new(organization(1), Lane::Main, bytes, now(admin).await);
        main.count = i64::from(n);
        let side = Rows::new(organization(2), Lane::Side, bytes + 7, now(admin).await);
        let rows = vec![main, side];
        let position = insert(admin, &rows).await;
        out.push((rows, position));
    }
    out
}

fn flat(batches: &[(Vec<Rows>, Position)]) -> Vec<Rows> {
    batches.iter().flat_map(|(rows, _)| rows.clone()).collect()
}

/// The worker processed `rows` up to `position` (J and `org_processed_bytes`).
async fn worker_at(admin: &PgPool, rows: &[Rows], position: &Position) {
    set_journal_cursor(admin, position).await;
    for ((organization, lane), bytes) in lanes(rows) {
        let lane = Lane::from_code(lane).expect("lane");
        set_processed(admin, organization, lane, bytes).await;
    }
}

/// Wrong counters the recount must overwrite (an orphan row becomes 0).
async fn corrupt(admin: &PgPool) {
    set_accepted(admin, organization(1), Lane::Main, 5).await;
    set_accepted(admin, organization(9), Lane::Side, 777).await;
}

/// Starts a sampler whose first cycle holds after its read snapshot.
async fn held_start(
    admin: &PgPool,
) -> (
    Sampler,
    std::sync::Arc<metrilark_ingestion::journal_pg::Gate>,
) {
    terminate_samplers(admin).await;
    let held = gate();
    let hooks = SamplerTestHooks {
        after_snapshot: Some(held.clone()),
        ..SamplerTestHooks::default()
    };
    let sampler = Sampler::start(config("e6-start"), Recorder::default(), hooks);
    entered(&held, Duration::from_secs(20)).await;
    (sampler, held)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn recount_adds_when_the_sampler_is_ahead_of_the_worker() {
    let admin = reset().await;
    let counting = Sampler::plain("e6-start");
    let all = batches(&admin).await;
    settle(&admin, &all[2].1).await;
    counting.stop().await.expect("stop");
    // J at batch 1 < Sc at batch 3.
    worker_at(&admin, &all[0].0, &all[0].1).await;
    corrupt(&admin).await;
    let (sampler, held) = held_start(&admin).await;
    // The recount committed before the first cycle read: its result alone.
    assert_eq!(
        accepted(&admin).await,
        lanes(&flat(&all)),
        "processed + Σ(J, Sc]"
    );
    open(&held);
    let done = sampler
        .await_event("budget_sampler_recount_done", Duration::from_secs(10))
        .await;
    assert!(
        matches!(
            done,
            SamplerEvent::RecountDone {
                direction: "add",
                ..
            }
        ),
        "{done:?}"
    );
    settle(&admin, &all[2].1).await;
    assert_eq!(
        accepted(&admin).await,
        lanes(&flat(&all)),
        "nothing counted twice"
    );
    sampler.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn recount_subtracts_when_the_worker_is_ahead() {
    let admin = reset().await;
    let counting = Sampler::plain("e6-start");
    let first = insert(
        &admin,
        &[Rows::new(
            organization(1),
            Lane::Main,
            900,
            now(&admin).await,
        )],
    )
    .await;
    settle(&admin, &first).await;
    counting.stop().await.expect("stop");
    let mut all = batches(&admin).await;
    let counted = Rows::new(organization(1), Lane::Main, 900, now(&admin).await);
    all.insert(0, (vec![counted], first));
    // Sc at the first row < J at the last batch: the worker processed all.
    worker_at(&admin, &flat(&all), &all[3].1).await;
    corrupt(&admin).await;
    let (sampler, held) = held_start(&admin).await;
    // The recount committed before the first cycle read: its result alone.
    assert_eq!(
        accepted(&admin).await,
        lanes(&[counted]),
        "processed − Σ(Sc, J]"
    );
    open(&held);
    let done = sampler
        .await_event("budget_sampler_recount_done", Duration::from_secs(10))
        .await;
    assert!(
        matches!(
            done,
            SamplerEvent::RecountDone {
                direction: "subtract",
                ..
            }
        ),
        "{done:?}"
    );
    settle(&admin, &all[3].1).await;
    assert_eq!(accepted(&admin).await, lanes(&flat(&all)));
    assert_eq!(
        crate::fixture::global(&admin).await.values[0],
        0,
        "all processed"
    );
    sampler.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn crash_during_recount_writes_nothing_and_no_snapshot_before_it() {
    let admin = reset().await;
    let counting = Sampler::plain("e6-start");
    let all = batches(&admin).await;
    settle(&admin, &all[2].1).await;
    counting.stop().await.expect("stop");
    exec_ok(&admin, "DELETE FROM journal.budget_snapshot").await;
    corrupt(&admin).await;
    let wrong = accepted(&admin).await;
    let mut reader = BudgetSnapshotReader::new(ingest_pool().await);
    let held = gate();
    let hooks = SamplerTestHooks {
        during_recount: Some(held.clone()),
        ..SamplerTestHooks::default()
    };
    let sampler = Sampler::start(config("e6-crash"), Recorder::default(), hooks);
    entered(&held, Duration::from_secs(20)).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        written_at(&admin).await.is_none(),
        "no snapshot before the recount"
    );
    assert_eq!(
        verdict(&mut reader, organization(1), Lane::Main).await,
        Err(BudgetRefusal::Missing)
    );
    sampler.crash().await;
    eventually("crashed sessions gone", Duration::from_secs(10), || async {
        crate::fixture::backends(&admin, "budget_sampler").await == 0
    })
    .await;
    assert_eq!(
        accepted(&admin).await,
        wrong,
        "the interrupted recount wrote nothing"
    );
    assert!(written_at(&admin).await.is_none());
    let restarted = Sampler::plain("e6-crash");
    restarted
        .await_event("budget_sampler_recount_done", Duration::from_secs(10))
        .await;
    settle(&admin, &all[2].1).await;
    assert_eq!(accepted(&admin).await, lanes(&flat(&all)));
    assert_eq!(
        verdict(&mut reader, organization(1), Lane::Main).await,
        Ok(())
    );
    restarted.stop().await.expect("stop");
    shutdown_during_startup_recount_releases_its_snapshot().await;
}

async fn shutdown_during_startup_recount_releases_its_snapshot() {
    let admin = reset().await;
    let held = gate();
    let sampler = Sampler::start(
        config("e6-stop-recount"),
        Recorder::default(),
        SamplerTestHooks {
            during_recount: Some(held.clone()),
            ..SamplerTestHooks::default()
        },
    );
    entered(&held, Duration::from_secs(20)).await;
    let before = accepted(&admin).await;
    let events = sampler.event_log();
    tokio::time::timeout(Duration::from_secs(2), sampler.stop())
        .await
        .expect("bounded stop")
        .expect("stop");
    eventually(
        "recount snapshot released",
        Duration::from_secs(6),
        || async { crate::fixture::backends(&admin, "budget_sampler").await == 0 },
    )
    .await;
    assert_eq!(accepted(&admin).await, before);
    assert!(written_at(&admin).await.is_none());
    assert!(
        events
            .lock()
            .expect("events")
            .iter()
            .any(|e| matches!(e, SamplerEvent::Stopping { .. }))
    );
    assert!(
        !events
            .lock()
            .expect("events")
            .iter()
            .any(|e| matches!(e, SamplerEvent::RecountDone { .. }))
    );
}
