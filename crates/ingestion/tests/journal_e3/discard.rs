//! Physical discard without pool reuse, EOF/drop/kill and no CancelRequest.
use crate::proxy::{Proxy, send_cancel_request};
use crate::support::{
    Batch, Event, Harness, Outcome, Standby, admin, await_activity, await_backend_gone,
    await_no_activity, await_sync_standby, backend_alive, count_event_keys, count_events,
    engine_error, env, environment, event_id, harness, outcomes, production, write_now,
};
use metrilark_ingestion::journal_pg::{
    AfterLocks, CountedBoundary, Deadlines, EngineError, Gate, Persistence, Step, TestHooks,
};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

fn last_pid(trace: &Arc<Mutex<Vec<Step>>>) -> i32 {
    trace
        .lock()
        .expect("trace")
        .iter()
        .rev()
        .find_map(|step| {
            if let Step::BackendPid(pid) = step {
                Some(*pid)
            } else {
                None
            }
        })
        .expect("pid")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn dropped_future_discards_connection_without_pool_reuse() {
    let admin = admin().await;
    let trace = Arc::new(Mutex::new(Vec::new()));
    let block = Arc::new(AtomicBool::new(false));
    let blocking = Arc::clone(&block);
    let stall: AfterLocks = Arc::new(move |_| {
        let stall = blocking.load(Ordering::SeqCst);
        Box::pin(async move {
            if stall {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        })
    });
    let hooks = TestHooks {
        trace: Some(Arc::clone(&trace)),
        after_locks: Some(stall),
        ..TestHooks::default()
    };
    let harness = Arc::new(harness(1, production(), hooks).await);
    let env = environment();
    for label in ["one", "two"] {
        assert_eq!(
            outcomes(
                write_now(
                    &harness,
                    &Batch::new(env, vec![Event::new(&event_id(label))])
                )
                .await
            )
            .0,
            vec![Outcome::Accepted]
        );
    }
    let reused = last_pid(&trace);
    assert_eq!(
        harness.proxy.connections(),
        1,
        "positive control: a clean connection is reused"
    );
    block.store(true, Ordering::SeqCst);
    let dropped = Batch::new(env, vec![Event::new(&event_id("dropped"))]);
    let task = {
        let (harness, dropped) = (Arc::clone(&harness), dropped.clone());
        tokio::spawn(async move { write_now(&harness, &dropped).await })
    };
    await_activity(
        &admin,
        &format!("pid = {reused} AND state = 'idle in transaction'"),
    )
    .await;
    task.abort();
    assert!(task.await.expect_err("aborted").is_cancelled());
    block.store(false, Ordering::SeqCst);
    assert_eq!(
        harness.engine.discarded_connections(),
        1,
        "dropped future discards its connection"
    );
    await_backend_gone(&admin, reused).await;
    assert_eq!(
        count_events(&admin, &dropped.events[0].id).await,
        0,
        "nothing committed"
    );
    assert_eq!(
        outcomes(
            write_now(
                &harness,
                &Batch::new(env, vec![Event::new(&event_id("three"))])
            )
            .await
        )
        .0,
        vec![Outcome::Accepted]
    );
    assert_ne!(
        last_pid(&trace),
        reused,
        "a new backend serves the next request"
    );
    assert_eq!(
        harness.proxy.connections(),
        2,
        "a new physical connection, no pool reuse"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn eof_before_and_during_commit_is_unavailable_and_discarded() {
    let admin = admin().await;
    // EOF before COMMIT: the proxy cuts the connection right after the locks.
    let slot: Arc<OnceLock<Arc<Proxy>>> = Arc::new(OnceLock::new());
    let cut = Arc::clone(&slot);
    let sever: AfterLocks = Arc::new(move |_| {
        if let Some(proxy) = cut.get() {
            proxy.sever_all();
        }
        Box::pin(async {})
    });
    let early = harness(
        1,
        production(),
        TestHooks {
            after_locks: Some(sever),
            ..TestHooks::default()
        },
    )
    .await;
    slot.set(Arc::clone(&early.proxy)).expect("slot");
    let id = event_id("eofearly");
    let error =
        engine_error(write_now(&early, &Batch::new(environment(), vec![Event::new(&id)])).await);
    assert_eq!(error, EngineError::ConnectionLost);
    assert_eq!(
        (
            error.disposition().persistence,
            early.engine.discarded_connections()
        ),
        (Persistence::NotWritten, 1)
    );
    assert_eq!(
        (
            count_events(&admin, &id).await,
            count_event_keys(&admin, &id).await
        ),
        (0, 0)
    );
    assert!(
        metrilark_ingestion::pg_writer::PgJournalWriter::new(early.engine.clone(), early.origin)
            .local_delta()
            .uncounted(CountedBoundary {
                epoch: early.origin.epoch,
                txid: None,
            })
            .expect("known delta before COMMIT")
            .is_empty()
    );
    // EOF during COMMIT (waiting for SyncRep): unknown outcome, never an ACK.
    let during = harness(1, production(), TestHooks::default()).await;
    let batch = Batch::new(environment(), vec![Event::new(&event_id("eofcommit"))]);
    let mut standby = Standby::stop();
    let task = {
        let (engine_batch, proxy) = (batch.clone(), Arc::clone(&during.proxy));
        let during = Arc::new(during);
        let writer = Arc::clone(&during);
        let handle = tokio::spawn(async move { write_now(&writer, &engine_batch).await });
        (handle, proxy, during)
    };
    let pid = await_activity(&admin, "wait_event = 'SyncRep'").await;
    task.1.sever_all();
    let error = engine_error(task.0.await.expect("join"));
    assert_eq!(error, EngineError::CommitUnknown);
    assert_eq!(error.disposition().persistence, Persistence::Unknown);
    assert_eq!(task.2.engine.discarded_connections(), 1);
    assert_eq!(
        metrilark_ingestion::pg_writer::PgJournalWriter::new(task.2.engine.clone(), task.2.origin)
            .local_delta()
            .uncounted(CountedBoundary {
                epoch: task.2.origin.epoch,
                txid: None,
            })
            .expect("unknown COMMIT is conservative")
            .values()
            .sum::<i64>(),
        1
    );
    assert!(
        backend_alive(&admin, pid).await,
        "the backend still waits for SyncRep after EOF"
    );
    standby.resume();
    await_sync_standby(&admin).await;
    await_backend_gone(&admin, pid).await;
    assert_eq!(
        count_events(&admin, &batch.events[0].id).await,
        1,
        "late COMMIT, no ACK"
    );
    let retry = harness(1, production(), TestHooks::default()).await;
    assert!(matches!(
        outcomes(write_now(&retry, &batch).await).0.as_slice(),
        [Outcome::Duplicate { .. }]
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn no_cancel_request_is_ever_sent() {
    let admin = admin().await;
    let gate = Arc::new(Gate::default());
    let holder = Arc::new(
        harness(
            1,
            production(),
            TestHooks {
                before_commit: Some(Arc::clone(&gate)),
                ..TestHooks::default()
            },
        )
        .await,
    );
    let env = environment();
    let batch = Batch::new(env, vec![Event::new(&event_id("cancel"))]);
    let held = {
        let (holder, batch) = (Arc::clone(&holder), batch.clone());
        tokio::spawn(async move { write_now(&holder, &batch).await })
    };
    gate.entered().await;
    // 1. Client transaction bound expires while the statement waits for a lock.
    let short = Deadlines::for_tests(
        Duration::from_secs(2),
        Duration::from_secs(25),
        Duration::from_secs(1),
        Duration::from_secs(2),
    );
    let timed = harness(1, short, TestHooks::default()).await;
    assert_eq!(
        engine_error(write_now(&timed, &batch).await),
        EngineError::TransactionDeadline
    );
    // Its discarded backend keeps waiting server-side until lock_timeout, then exits.
    await_no_activity(&admin, ADVISORY_WAIT).await;
    // 2. The future is dropped while the statement waits for a lock.
    let dropped = Arc::new(harness(1, production(), TestHooks::default()).await);
    let task = {
        let (dropped, batch) = (Arc::clone(&dropped), batch.clone());
        tokio::spawn(async move { write_now(&dropped, &batch).await })
    };
    await_activity(&admin, ADVISORY_WAIT).await;
    task.abort();
    assert!(task.await.expect_err("aborted").is_cancelled());
    gate.release();
    assert_eq!(
        outcomes(held.await.expect("join")).0,
        vec![Outcome::Accepted]
    );
    // 3. COMMIT times out while waiting for SyncRep (paused standby).
    let ack = Deadlines::for_tests(
        Duration::from_secs(2),
        Duration::from_secs(2),
        Duration::from_secs(8),
        Duration::from_secs(2),
    );
    let committing = harness(1, ack, TestHooks::default()).await;
    let mut standby = Standby::pause();
    let error = engine_error(
        write_now(
            &committing,
            &Batch::new(env, vec![Event::new(&event_id("ackcut"))]),
        )
        .await,
    );
    assert_eq!(
        error,
        EngineError::AckDeadline {
            persistence: Persistence::Unknown
        }
    );
    standby.resume();
    await_sync_standby(&admin).await;
    for (label, proxy, engine) in [
        ("timeout", &timed.proxy, &timed.engine),
        ("drop", &dropped.proxy, &dropped.engine),
        ("commit", &committing.proxy, &committing.engine),
    ] {
        assert_eq!(engine.discarded_connections(), 1, "{label}: discarded");
        assert_eq!(
            proxy.cancels(),
            0,
            "{label}: no CancelRequest reached the server"
        );
    }
    // Positive control: the detector does see a real CancelRequest packet.
    send_cancel_request(timed.proxy.port, 0, 0).await;
    assert_eq!(timed.proxy.cancels(), 1, "detector positive control");
}

const ADVISORY_WAIT: &str = "wait_event_type = 'Lock' AND wait_event = 'advisory'";
// libtest prints "test <name> ... " before the child output on the same line.
const CHILD_MARKER: &str = "E3-CHILD-COMMITTED";
const TEST_PATH: &str = "discard::process_kill_after_commit_keeps_exactly_one_record";

/// Child role: COMMIT, report it, then wait for SIGKILL before any ACK.
async fn child(env_id: Uuid, id: String) {
    let gate = Arc::new(Gate::default());
    let harness = Arc::new(
        harness(
            1,
            production(),
            TestHooks {
                after_commit: Some(Arc::clone(&gate)),
                ..TestHooks::default()
            },
        )
        .await,
    );
    let batch = Batch::new(env_id, vec![Event::new(&id)]);
    let writer = Arc::clone(&harness);
    tokio::spawn(async move { write_now(&writer, &batch).await });
    gate.entered().await;
    let mut stdout = std::io::stdout();
    writeln!(stdout, "{CHILD_MARKER}").expect("marker");
    stdout.flush().expect("flush");
    tokio::time::sleep(Duration::from_secs(120)).await;
    panic!("the parent must kill this process before any ACK");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn process_kill_after_commit_keeps_exactly_one_record() {
    if let Ok(id) = std::env::var("METRILARK_E3_CHILD_EVENT") {
        let env_id = Uuid::parse_str(&env("METRILARK_E3_CHILD_ENV")).expect("child env");
        return child(env_id, id).await;
    }
    let admin = admin().await;
    let (env_id, id) = (environment(), event_id("killed"));
    let mut process = Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            TEST_PATH,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("METRILARK_E3_CHILD_EVENT", &id)
        .env("METRILARK_E3_CHILD_ENV", env_id.to_string())
        .stdout(Stdio::piped())
        .spawn()
        .expect("child");
    let stdout = process.stdout.take().expect("stdout");
    let found = tokio::task::spawn_blocking(move || {
        BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .any(|line| line.ends_with(CHILD_MARKER))
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    let committed = tokio::time::timeout_at(deadline, found)
        .await
        .expect("child reported COMMIT")
        .expect("reader");
    assert!(committed, "child exited before COMMIT");
    process.kill().expect("SIGKILL after COMMIT, before ACK");
    process.wait().expect("reaped");
    assert_eq!(
        (
            count_events(&admin, &id).await,
            count_event_keys(&admin, &id).await
        ),
        (1, 1),
        "commit survives the kill"
    );
    let retry: Harness = harness(1, production(), TestHooks::default()).await;
    assert!(matches!(
        outcomes(write_now(&retry, &Batch::new(env_id, vec![Event::new(&id)])).await)
            .0
            .as_slice(),
        [Outcome::Duplicate { .. }]
    ));
    assert_eq!(
        count_events(&admin, &id).await,
        1,
        "the retry creates no second record"
    );
}
