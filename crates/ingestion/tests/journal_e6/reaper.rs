//! D7 (10): the real guard reaper (sampler bound scaled to 25 s, xid bound 20 s) against the real sampler: a recount held
//! past the (scaled) 11 min sampler bound and a cycle write transaction with
//! an xid older than 20 s are terminated; nothing of them is committed and
//! the next leadership counts every row exactly once.
use crate::e4::{Build, Guard, Scaled};
use crate::fixture::{
    Rows, accepted, exec_ok, insert, lanes, now, organization, reset, sampler_cursor, settle,
    written_at,
};
use crate::sampler::{Recorder, Sampler, config, entered, gate, open};
use metrilark_ingestion::budget_sampler::{Lane, SamplerTestHooks};
use std::time::Duration;
use tokio::time::Instant;

async fn await_terminated(guard: &Guard, count: usize, within: Duration) {
    let deadline = Instant::now() + within;
    loop {
        let sampler_lines: Vec<String> = guard
            .events("journal_guard_terminated")
            .into_iter()
            .filter(|line| line.contains("\"guard_role\":\"budget_sampler\""))
            .collect();
        if sampler_lines.len() >= count {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "reaper lines: {:?}",
            guard.lines()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn reaper_ends_a_held_recount_and_an_old_cycle_transaction() {
    let admin = reset().await;
    let scaled = Scaled {
        sampler_xact_ms: Some(25_000),
        ..Scaled::default()
    };
    // A held gate leaves the session idle in transaction: the role's 5 s
    // idle bound would end it first. Raised here (as E4 raises session
    // bounds) so that only the reaper ends these transactions; `reset`
    // restores the migration value.
    exec_ok(
        &admin,
        "ALTER ROLE budget_sampler SET idle_in_transaction_session_timeout = 0",
    )
    .await;
    let guard = Guard::on_primary(Build::Hooks, scaled).await;
    let mut rows = vec![Rows::new(
        organization(1),
        Lane::Main,
        800,
        now(&admin).await,
    )];
    let first = insert(&admin, &rows).await;
    // 1. The recount snapshot (REPEATABLE READ, no xid) held past the bound.
    let recount = gate();
    let hooks = SamplerTestHooks {
        during_recount: Some(recount.clone()),
        ..SamplerTestHooks::default()
    };
    let sampler = Sampler::start(config("e6-reaper"), Recorder::default(), hooks);
    entered(&recount, Duration::from_secs(20)).await;
    await_terminated(&guard, 1, Duration::from_secs(35)).await;
    assert!(
        written_at(&admin).await.is_none(),
        "no snapshot before a recount"
    );
    open(&recount);
    settle(&admin, &first).await;
    assert_eq!(accepted(&admin).await, lanes(&rows));
    sampler.stop().await.expect("stop");
    // 2. A cycle write transaction (xid, counters applied) held > 20 s.
    let more = Rows::new(organization(2), Lane::Side, 333, now(&admin).await);
    let second = insert(&admin, &[more]).await;
    let held = gate();
    let hooks = SamplerTestHooks {
        before_commit: Some(held.clone()),
        ..SamplerTestHooks::default()
    };
    let sampler = Sampler::start(config("e6-reaper"), Recorder::default(), hooks);
    entered(&held, Duration::from_secs(20)).await;
    let entered_at = Instant::now();
    await_terminated(&guard, 2, Duration::from_secs(26)).await;
    assert!(
        entered_at.elapsed() >= Duration::from_secs(19),
        "only past 20 s"
    );
    assert_eq!(sampler_cursor(&admin).await, Some(Some(first.clone())));
    assert_eq!(
        accepted(&admin).await,
        lanes(&rows),
        "nothing of the reaped cycle"
    );
    open(&held);
    sampler
        .await_event("budget_sampler_leader_lost", Duration::from_secs(10))
        .await;
    settle(&admin, &second).await;
    rows.push(more);
    assert_eq!(
        accepted(&admin).await,
        lanes(&rows),
        "exactly once after the new leadership"
    );
    sampler.stop().await.expect("stop");
    guard.kill().await;
    reset().await;
}
