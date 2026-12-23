//! The fixes after the independent review of `metrilark-host` (4-08
//! S19d): the node's own proof before an active record is retired (F1),
//! a session that outlives an in-flight wipe (F2), a session that ends on
//! its deadline with an idle open stdin (F3), and the session protocol and
//! state directory negatives.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{Fleet, REJOIN, SharedFleet, node, paths, session_with};
use crate::fencing::fake::{Scratch, id, writer};
use crate::fencing::node_step::{NodeStep, SESSION_LIMIT};
use crate::fencing::record_wire::{MAX_FRAME, Request, Response, read_frame, write_frame};
use crate::host::node::{CLOSED, RETIRED, SESSION};
use crate::host::{HostError, Node, run_step, session};
use crate::restore::core::allocator::AllocatorError;
use crate::restore::core::host_record::{
    HostRecord, HostRecords as _, RecordError, Slot, State, retire,
};

/// What the node answers one replace of `record` in a session of its own.
async fn node_answer(node: &Node, fleet: &SharedFleet, record: &HostRecord) -> Response {
    let request = Request::Replace {
        record: String::from_utf8(record.encode()).expect("encoding"),
    };
    let mut input = Vec::new();
    write_frame(&mut input, &request).await.expect("frame");
    let mut output = Vec::new();
    let served = session::serve(
        node,
        Slot::A,
        REJOIN,
        &mut fleet.clone(),
        &mut input.as_slice(),
        &mut output,
        tokio::time::Instant::now() + SESSION_LIMIT,
    )
    .await;
    assert_eq!(served, Ok(()));
    let mut frames = output.as_slice();
    let ready: Option<Response> = read_frame(&mut frames).await.expect("ready");
    assert!(matches!(ready, Some(Response::Ready { .. })), "{ready:?}");
    read_frame(&mut frames)
        .await
        .expect("answer")
        .expect("one answer")
}

fn refused(code: &str) -> Response {
    Response::Refused {
        code: code.to_owned(),
    }
}

/// Active → retired needs `rejoin.closed` of this very operation and no
/// application nor this slot's journal-guard running; otherwise the record
/// stays active and the wipe keeps refusing (F1).
#[tokio::test]
async fn retire_is_refused_while_a_writer_runs_or_without_this_operations_close() {
    let scratch = Scratch::new("host-retire-proof");
    let node = node(&scratch, "journal-a\n").expect("node");
    let active = writer(Slot::A, 11);
    node.store()
        .lock()
        .expect("lock")
        .replace(&active)
        .expect("active");
    let retired = retire(&active).expect("retired");
    let fleet = SharedFleet::running(&["ingest", "journal-guard-a", "journal-pg-a"]);

    let not_closed = refused("writers_not_closed_by_operation");
    assert_eq!(node_answer(&node, &fleet, &retired).await, not_closed);
    node.set_marker(CLOSED, id(0x78))
        .expect("another operation");
    assert_eq!(node_answer(&node, &fleet, &retired).await, not_closed);
    node.set_marker(CLOSED, REJOIN).expect("this operation");
    let running = refused("writers_still_running");
    assert_eq!(
        node_answer(&node, &fleet, &retired).await,
        running,
        "ingest"
    );
    fleet.fleet().running = vec!["journal-guard-a".to_owned()];
    assert_eq!(node_answer(&node, &fleet, &retired).await, running, "guard");
    assert_eq!(node.marker(RETIRED), Ok(None));
    assert_eq!(
        node.record()
            .map(|record| record.map(|record| record.state)),
        Ok(Some(State::Active))
    );

    let (records, server) = session_with(&node, REJOIN, fleet.clone()).await;
    assert_eq!(
        records.replace_record(&retired).await,
        Err(AllocatorError::Record("writers_still_running")),
        "the operator sees a refusal too"
    );
    assert_eq!(
        run_step(&node, &mut fleet.clone(), NodeStep::Wipe(Slot::A), REJOIN),
        Err(HostError::Refused("slot_is_active_writer"))
    );
    assert!(node.pgdata().join("PG_VERSION").exists());
    // Only the slot's own Postgres is left: the proof holds.
    fleet.fleet().running = vec!["journal-pg-a".to_owned()];
    records.replace_record(&retired).await.expect("retire");
    assert_eq!(node.marker(RETIRED), Ok(Some(REJOIN)));
    drop(records);
    assert_eq!(server.await.expect("server"), Ok(()));
}

/// A wipe holds the slot-change lock until PGDATA is gone. A session whose
/// operator drops meanwhile keeps `host.lock` until that lock is free, so
/// journal-init cannot take the slot while it is still being unlinked (F2).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_session_keeps_host_lock_until_an_inflight_wipe_ends() {
    let scratch = Scratch::new("host-inflight-wipe");
    let node = node(&scratch, "journal-a\n").expect("node");
    let (records, server) = session_with(&node, REJOIN, SharedFleet::default()).await;
    // What a wipe in its destroy holds.
    let wiping = node.changing_slot().expect("wipe in flight");
    drop(records);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!server.is_finished(), "the session waits for the wipe");
    assert_eq!(node.store().lock().err(), Some(RecordError::Busy));
    assert_eq!(
        node.marker(SESSION),
        Ok(None),
        "the wipe's re-check refuses"
    );
    drop(wiping);
    assert_eq!(server.await.expect("server"), Ok(()));
    assert!(node.store().lock().is_ok(), "released after the wipe");
}

/// Set only in the child process of the test below.
const IDLE_CHILD: &str = "METRILARK_HOST_TEST_IDLE_STDIN_CHILD";

#[test]
#[ignore = "run in its own process by a_session_past_its_deadline_exits_with_an_idle_open_stdin"]
fn idle_stdin_session_child() {
    if std::env::var_os(IDLE_CHILD).is_none() {
        return;
    }
    let scratch = Scratch::new("host-idle-stdin");
    let node = node(&scratch, "journal-a\n").expect("node");
    let result = crate::host::rejoin_session(
        &node,
        &mut Fleet::default(),
        Slot::A,
        REJOIN,
        Duration::from_millis(200),
    );
    assert_eq!(result, Err(HostError::Retry("rejoin_session_deadline")));
}

/// The real stdin reader of a session whose peer keeps the pipe open but
/// sends nothing must not keep the process alive past the deadline (F3).
#[test]
fn a_session_past_its_deadline_exits_with_an_idle_open_stdin() {
    let mut child = Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "host::tests::rejoin_fixes::idle_stdin_session_child",
            "--ignored",
            "--test-threads=1",
        ])
        .env(IDLE_CHILD, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("child");
    let _idle_stdin = child.stdin.take().expect("stdin");
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break Some(status);
        }
        if started.elapsed() > Duration::from_secs(30) {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let Some(status) = status else {
        let _ = child.kill();
        let _ = child.wait();
        panic!("the session process hung on its idle stdin");
    };
    assert!(status.success(), "{status:?}");
}

async fn serve_bytes(node: &Node, bytes: &[u8]) -> Result<(), HostError> {
    session::serve(
        node,
        Slot::A,
        REJOIN,
        &mut Fleet::default(),
        &mut &*bytes,
        &mut tokio::io::sink(),
        tokio::time::Instant::now() + SESSION_LIMIT,
    )
    .await
}

/// An oversize frame, a frame cut off before its newline, and bytes after
/// the last frame each end the session as malformed, with the lock and
/// the session marker gone.
#[tokio::test]
async fn a_session_refuses_oversize_cut_and_trailing_frames() {
    let scratch = Scratch::new("host-frames");
    let node = node(&scratch, "journal-a\n").expect("node");
    let mut read = Vec::new();
    write_frame(&mut read, &Request::Read).await.expect("frame");
    let mut oversize = b"{\"frame\":\"read\",\"pad\":\"".to_vec();
    oversize.resize(MAX_FRAME + 16, b'x');
    oversize.extend_from_slice(b"\"}\n");
    let cut = read[..read.len() - 1].to_vec();
    let mut trailing = read.clone();
    trailing.extend_from_slice(b"{\"frame\"");
    for (name, bytes) in [("oversize", oversize), ("cut", cut), ("trailing", trailing)] {
        assert_eq!(
            serve_bytes(&node, &bytes).await,
            Err(HostError::Refused("rejoin_session_malformed")),
            "{name}"
        );
        assert_eq!(node.marker(SESSION), Ok(None), "{name}");
        assert!(node.store().lock().is_ok(), "{name}");
    }
    assert_eq!(node.record(), Ok(None));
}

/// Root never creates `host.lock`: without journal-init's lock there is no
/// session, and no lock file appears (F4). The test runs as root's
/// stand-in, so the slot belongs to another uid here.
#[tokio::test]
async fn a_session_without_host_lock_is_refused() {
    let scratch = Scratch::new("host-no-lock");
    let own = node(&scratch, "journal-a\n").expect("node");
    fs::remove_file(own.slot_dir.join("host.lock")).expect("remove lock");
    let mut paths = paths(&scratch, scratch.0.join("compose-profiles"));
    paths.slot_owners.slot_a = paths.root.wrapping_add(1);
    let node = Node::load(&paths).expect("node of another slot account");
    assert_eq!(
        serve_bytes(&node, b"").await,
        Err(HostError::Refused("host_lock_absent"))
    );
    assert!(!node.slot_dir.join("host.lock").exists());
    assert_eq!(
        node.session_held_by(REJOIN),
        Err(HostError::Refused("host_lock_absent"))
    );
}

/// The markers decide what may be wiped, so their directories must be
/// root's own real directories.
#[test]
fn a_loose_or_linked_state_directory_is_untrusted() {
    let scratch = Scratch::new("host-state-root");
    node(&scratch, "journal-a\n").expect("node");
    let paths = paths(&scratch, scratch.0.join("compose-profiles"));
    let untrusted = Err(HostError::Refused("host_state_dir_untrusted"));
    let load = || Node::load(&paths).map(|node| node.slot);

    fs::set_permissions(&paths.state_root, fs::Permissions::from_mode(0o770)).expect("mode");
    assert_eq!(load(), untrusted, "group-writable state root");
    fs::set_permissions(&paths.state_root, fs::Permissions::from_mode(0o700)).expect("mode");
    assert_eq!(load(), Ok(Slot::A));

    let real = scratch.0.join("state-elsewhere");
    fs::rename(&paths.state_root, &real).expect("move");
    std::os::unix::fs::symlink(&real, &paths.state_root).expect("link");
    assert_eq!(load(), untrusted, "symlinked state root");
    fs::remove_file(&paths.state_root).expect("unlink");
    fs::rename(&real, &paths.state_root).expect("back");

    let slot_state = paths.state_root.join("slot_a");
    fs::set_permissions(&slot_state, fs::Permissions::from_mode(0o720)).expect("mode");
    assert_eq!(load(), untrusted, "group-writable slot state");
}
