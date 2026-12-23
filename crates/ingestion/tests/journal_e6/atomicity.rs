//! D7 (4): the cycle is one transaction: a hook refusal before COMMIT, a
//! cursor CAS conflict on live PG and a lost leader lock write nothing; of
//! two instances only the lock holder writes.
use crate::fixture::{
    Rows, accepted, await_cycle, eventually, insert, lanes, leader_pid, now, organization, reset,
    sampler_cursor, settle, written_at,
};
use crate::sampler::{Recorder, Sampler, config, entered, gate, open};
use metrilark_ingestion::budget_sampler::{Lane, SamplerEvent, SamplerTestHooks};
use sqlx::PgPool;
use std::sync::atomic::Ordering;
use std::time::Duration;

async fn rows(admin: &PgPool, count: i64) -> (Vec<Rows>, crate::fixture::Position) {
    let mut main = Rows::new(organization(1), Lane::Main, 1_200, now(admin).await);
    main.count = count;
    let side = Rows::new(organization(2), Lane::Side, 640, now(admin).await);
    let position = insert(admin, &[main, side]).await;
    (vec![main, side], position)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn hook_refusal_rolls_back_the_whole_cycle() {
    let admin = reset().await;
    let hook = Recorder::default();
    let sampler = Sampler::start(config("e6-hook"), hook.clone(), SamplerTestHooks::default());
    let (mut all, first) = rows(&admin, 2).await;
    settle(&admin, &first).await;
    hook.refuse.store(true, Ordering::SeqCst);
    let (more, second) = rows(&admin, 3).await;
    let failed = sampler
        .await_event("budget_sampler_step_failed", Duration::from_secs(10))
        .await;
    assert_eq!(
        failed,
        SamplerEvent::StepFailed {
            step: "e6_hook_refused",
            sqlstate: None
        }
    );
    let before = (
        accepted(&admin).await,
        sampler_cursor(&admin).await,
        written_at(&admin).await,
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    // ≈10 refused cycles: counters, cursor, snapshot rows and the hook's own write rolled back.
    assert_eq!(
        (
            accepted(&admin).await,
            sampler_cursor(&admin).await,
            written_at(&admin).await
        ),
        before
    );
    assert_eq!(before.0, lanes(&all), "only the committed first batch");
    assert_eq!(before.1, Some(Some(first.clone())));
    assert_eq!(
        sampler.count("budget_sampler_step_failed"),
        1,
        "reported once"
    );
    hook.refuse.store(false, Ordering::SeqCst);
    settle(&admin, &second).await;
    all.extend(more);
    assert_eq!(accepted(&admin).await, lanes(&all), "each row exactly once");
    sampler.stop().await.expect("stop");
    shutdown_before_commit_rolls_back_counters_cursor_and_snapshot().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn cas_conflict_writes_nothing_and_the_next_leadership_recounts() {
    let admin = reset().await;
    let (mut all, first) = rows(&admin, 4).await;
    let held = gate();
    let hooks = SamplerTestHooks {
        after_snapshot: Some(held.clone()),
        ..SamplerTestHooks::default()
    };
    let sampler = Sampler::start(config("e6-cas"), Recorder::default(), hooks);
    entered(&held, Duration::from_secs(20)).await;
    assert_eq!(sampler_cursor(&admin).await, Some(None));
    // Another writer moves the cursor between the read snapshot and the write.
    sqlx::query("UPDATE journal.sampler_cursor SET txid = $1::xid8, seq = $2")
        .bind(&first.0)
        .bind(first.1 - 1)
        .execute(&admin)
        .await
        .expect("move cursor");
    open(&held);
    sampler
        .await_event("budget_sampler_cas_conflict", Duration::from_secs(10))
        .await;
    let lost = sampler
        .await_event("budget_sampler_leader_lost", Duration::from_secs(5))
        .await;
    assert_eq!(
        lost,
        SamplerEvent::LeaderLost {
            step: "budget_sampler_cas_conflict"
        }
    );
    assert!(
        written_at(&admin).await.is_none(),
        "the conflicted cycle wrote no snapshot"
    );
    // The next leadership recounts from the moved cursor and counts the rest.
    let (more, second) = rows(&admin, 1).await;
    settle(&admin, &second).await;
    all.extend(more);
    assert_eq!(accepted(&admin).await, lanes(&all));
    assert_eq!(sampler.count("budget_sampler_leader_acquired"), 2);
    sampler.stop().await.expect("stop");
}

fn leading(sampler: &Sampler) -> bool {
    sampler.count("budget_sampler_leader_acquired") > sampler.count("budget_sampler_leader_lost")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn only_the_leader_writes_and_a_lost_lock_hands_over() {
    let admin = reset().await;
    let (first_hook, second_hook) = (Recorder::default(), Recorder::default());
    let first = Sampler::start(
        config("e6-one"),
        first_hook.clone(),
        SamplerTestHooks::default(),
    );
    first
        .await_event("budget_sampler_leader_acquired", Duration::from_secs(10))
        .await;
    let second = Sampler::start(
        config("e6-two"),
        second_hook.clone(),
        SamplerTestHooks::default(),
    );
    let (mut all, position) = rows(&admin, 3).await;
    settle(&admin, &position).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        second.count("budget_sampler_leader_acquired"),
        0,
        "a follower"
    );
    assert!(
        second_hook.deltas().is_empty(),
        "the follower never ran a cycle"
    );
    assert!(!first_hook.deltas().is_empty());
    let heartbeats: i64 = sqlx::query_scalar("SELECT count(*) FROM journal.ingest_heartbeat WHERE instance_id IN ('e6-one', 'e6-two') AND seen_at > clock_timestamp() - interval '10 seconds'")
        .fetch_one(&admin)
        .await
        .expect("heartbeats");
    assert_eq!(heartbeats, 2, "both instances beat");
    await_cycle(&admin, Duration::from_secs(5)).await;
    assert_eq!(crate::fixture::global(&admin).await.values[7], 2, "n_live");
    // The leader's backend is terminated: its lock is gone, it stops writing.
    let pid = leader_pid(&admin).await.expect("leader");
    crate::fixture::exec_ok(&admin, &format!("SELECT pg_terminate_backend({pid})")).await;
    first
        .await_event("budget_sampler_leader_lost", Duration::from_secs(10))
        .await;
    eventually("a new leader", Duration::from_secs(10), || async {
        leader_pid(&admin).await.is_some_and(|new| new != pid)
    })
    .await;
    let (more, position) = rows(&admin, 2).await;
    all.extend(more);
    settle(&admin, &position).await;
    assert_eq!(
        accepted(&admin).await,
        lanes(&all),
        "exact across the handover"
    );
    // A crash of whoever leads now hands over to the other instance.
    let (crashed, survivor, survivor_hook) = if leading(&first) {
        (first, second, second_hook)
    } else {
        (second, first, first_hook)
    };
    let acquired = survivor.count("budget_sampler_leader_acquired");
    crashed.crash().await;
    eventually("survivor leads", Duration::from_secs(15), || async {
        survivor.count("budget_sampler_leader_acquired") > acquired
    })
    .await;
    let cycles = survivor_hook.deltas().len();
    let (more, position) = rows(&admin, 1).await;
    all.extend(more);
    settle(&admin, &position).await;
    assert!(survivor_hook.deltas().len() > cycles);
    assert_eq!(accepted(&admin).await, lanes(&all));
    survivor.stop().await.expect("stop");
}

async fn shutdown_before_commit_rolls_back_counters_cursor_and_snapshot() {
    let admin = reset().await;
    let (_, position) = rows(&admin, 3).await;
    let held = gate();
    let sampler = Sampler::start(
        config("e6-stop-write"),
        Recorder::default(),
        SamplerTestHooks {
            before_commit: Some(held.clone()),
            ..SamplerTestHooks::default()
        },
    );
    entered(&held, Duration::from_secs(20)).await;
    let before = (
        accepted(&admin).await,
        sampler_cursor(&admin).await,
        written_at(&admin).await,
    );
    let events = sampler.event_log();
    tokio::time::timeout(Duration::from_secs(2), sampler.stop())
        .await
        .expect("bounded stop")
        .expect("stop");
    eventually(
        "write transaction released",
        Duration::from_secs(6),
        || async { crate::fixture::backends(&admin, "budget_sampler").await == 0 },
    )
    .await;
    assert_eq!(
        (
            accepted(&admin).await,
            sampler_cursor(&admin).await,
            written_at(&admin).await
        ),
        before
    );
    assert!(
        events
            .lock()
            .expect("events")
            .iter()
            .any(|e| matches!(e, SamplerEvent::Stopping { .. }))
    );
    let restarted = Sampler::plain("e6-stop-write");
    settle(&admin, &position).await;
    assert_ne!(accepted(&admin).await, before.0);
    restarted.stop().await.expect("stop");
}
