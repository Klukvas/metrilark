//! The follow-ups of the review of the node program (4-08 S19d, round 2):
//! the wipe's own evidence that this operation's writers are closed (B1),
//! every non-closed Compose state counts as a writer (B2), and a session
//! end that waits for an in-flight wipe only so long (B3).

use std::time::Duration;

use tokio::io::BufReader;

use super::{Fleet, REJOIN, SharedFleet, node, session_with};
use crate::fencing::fake::{Scratch, id, writer};
use crate::fencing::node_step::NodeStep;
use crate::host::node::{CLOSED, SESSION};
use crate::host::{HostError, Node, run_step, session};
use crate::restore::core::host_record::{HostRecords as _, Slot, retire};

const WIPE: NodeStep = NodeStep::Wipe(Slot::A);

/// A node whose active record this rejoin retired under a live session,
/// as the operator leaves it right before the wipe.
async fn retired_under_session(
    name: &str,
    fleet: &SharedFleet,
) -> (
    Scratch,
    Node,
    crate::fencing::record_session::NodeRecords,
    tokio::task::JoinHandle<Result<(), HostError>>,
) {
    let scratch = Scratch::new(name);
    let node = node(&scratch, "journal-a\n").expect("node");
    let active = writer(Slot::A, 11);
    node.store()
        .lock()
        .expect("lock")
        .replace(&active)
        .expect("active");
    let (records, server) = session_with(&node, REJOIN, fleet.clone()).await;
    node.set_marker(CLOSED, REJOIN).expect("closed");
    records
        .replace_record(&retire(&active).expect("retire"))
        .await
        .expect("retired");
    (scratch, node, records, server)
}

/// Without this operation's `rejoin.closed` nothing is stopped and PGDATA
/// stays; with it a writer that came back (a restart policy after a
/// reboot) is stopped again, and one that does not stop keeps the wipe a
/// retry.
#[tokio::test]
async fn the_wipe_needs_this_operations_close_and_no_writer_open() {
    let fleet = SharedFleet::running(&["journal-pg-a"]);
    let (_scratch, node, records, server) = retired_under_session("wipe-closed", &fleet).await;

    for marker in [Some(id(0x78)), None] {
        match marker {
            Some(other) => node.set_marker(CLOSED, other).expect("another operation"),
            None => node.clear_marker(CLOSED).expect("cleared"),
        }
        assert_eq!(
            run_step(&node, &mut fleet.clone(), WIPE, REJOIN),
            Err(HostError::Refused("writers_not_closed_by_operation")),
            "{marker:?}"
        );
        assert!(fleet.fleet().stopped.is_empty(), "{marker:?}");
        assert!(node.pgdata().join("PG_VERSION").exists());
    }
    node.set_marker(CLOSED, REJOIN).expect("this operation");

    // A writer paused through the stop never counts as closed.
    fleet.fleet().held = vec!["worker".to_owned()];
    let stubborn = StubbornFleet(fleet.clone());
    assert_eq!(
        run_step(&node, &mut stubborn.clone(), WIPE, REJOIN),
        Err(HostError::Retry("writers_still_running"))
    );
    assert!(node.pgdata().join("PG_VERSION").exists());

    // Back after a reboot, running: the wipe stops it and goes on.
    fleet.fleet().held.clear();
    fleet.fleet().running = vec!["ingest".to_owned(), "journal-pg-a".to_owned()];
    run_step(&node, &mut fleet.clone(), WIPE, REJOIN).expect("wipe");
    assert!(fleet.fleet().stopped.contains(&"ingest".to_owned()));
    assert!(node.pgdata_is_empty().expect("pgdata"));
    // The rerun after a crash at any later point still passes.
    run_step(&node, &mut fleet.clone(), WIPE, REJOIN).expect("rerun");

    drop(records);
    assert_eq!(server.await.expect("server"), Ok(()));
}

/// Retiring the active record also counts paused or restarting writers
/// as not closed (B2).
#[tokio::test]
async fn a_paused_writer_is_not_closed_for_the_retire() {
    let scratch = Scratch::new("retire-paused");
    let node = node(&scratch, "journal-a\n").expect("node");
    let active = writer(Slot::A, 11);
    node.store()
        .lock()
        .expect("lock")
        .replace(&active)
        .expect("active");
    node.set_marker(CLOSED, REJOIN).expect("closed");
    let fleet = SharedFleet::running(&["journal-pg-a"]);
    fleet.fleet().held = vec!["salt-rotator".to_owned()];
    let (records, server) = session_with(&node, REJOIN, fleet.clone()).await;
    assert!(
        records
            .replace_record(&retire(&active).expect("retire"))
            .await
            .is_err()
    );
    assert_eq!(
        node.record()
            .map(|record| record.map(|record| record.state)),
        Ok(Some(active.state))
    );
    drop(records);
    assert_eq!(server.await.expect("server"), Ok(()));
}

/// A session whose end meets a slot change that does not end in time
/// gives up with a retry, and leaves neither `host.lock` nor its marker
/// (B3).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_end_waits_for_a_stuck_slot_change_only_so_long() {
    let scratch = Scratch::new("session-settle");
    let node = node(&scratch, "journal-a\n").expect("node");
    let (operator, host) = tokio::io::duplex(4096);
    let (host_read, mut host_write) = tokio::io::split(host);
    let served = node.clone();
    let server = tokio::spawn(async move {
        let mut reader = BufReader::new(host_read);
        session::serve_settled(
            &served,
            Slot::A,
            REJOIN,
            &mut Fleet::default(),
            (&mut reader, &mut host_write),
            tokio::time::Instant::now() + Duration::from_secs(60),
            Duration::from_millis(300),
        )
        .await
    });
    let mut operator = BufReader::new(operator);
    let ready: Option<crate::fencing::record_wire::Response> =
        crate::fencing::record_wire::read_frame(&mut operator)
            .await
            .expect("ready");
    assert!(ready.is_some());
    let stuck = node.changing_slot().expect("a stuck wipe");
    drop(operator);
    let ended = tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("bounded")
        .expect("server");
    assert_eq!(ended, Err(HostError::Retry("slot_change_unsettled")));
    assert!(node.store().lock().is_ok(), "host.lock released");
    assert_eq!(node.marker(SESSION), Ok(None));
    drop(stuck);
}

/// Services whose stop leaves every instance as it was.
#[derive(Clone)]
struct StubbornFleet(SharedFleet);

impl crate::host::Services for StubbornFleet {
    fn present(&mut self) -> Result<Vec<String>, HostError> {
        self.0.present()
    }
    fn running(&mut self) -> Result<Vec<String>, HostError> {
        self.0.running()
    }
    fn unclosed(&mut self) -> Result<Vec<String>, HostError> {
        self.0.unclosed()
    }
    fn stop(&mut self, services: &[String]) -> Result<(), HostError> {
        self.0.fleet().stopped.extend_from_slice(services);
        Ok(())
    }
    fn start(&mut self, service: &str, recreate: bool) -> Result<(), HostError> {
        self.0.start(service, recreate)
    }
}
