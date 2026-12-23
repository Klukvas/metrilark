//! The host binary's checks on a scratch node: its own slot only, the
//! rejoin session's lock and markers, and a wipe that never reaches the
//! active writer (review of S19c, 3).

use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::sync::{Arc, Mutex};

use tokio::io::BufReader;
use uuid::Uuid;

use super::node::{CLOSED, RETIRED, SESSION, WIPED};
use super::{HostError, Node, NodePaths, Services, SlotOwners, run_step, session, step_line};
use crate::fencing::fake::{Scratch, candidate, id, writer};
use crate::fencing::node_step::{NodeStep, SESSION_LIMIT};
use crate::fencing::record_session::NodeRecords;
use crate::restore::core::allocator::AllocatorError;
use crate::restore::core::host_record::{HostRecord, HostRecords, Slot, State};

const REJOIN: Uuid = Uuid::from_u128(0x77);

mod node_fixes;
mod promote;
mod recovery_fixes;
mod rejoin_fixes;

/// The services of a node, as a list.
#[derive(Default)]
struct Fleet {
    running: Vec<String>,
    /// Not running yet not closed either: paused, restarting, dead, ….
    held: Vec<String>,
    stopped: Vec<String>,
    disconnect_on_stop: Option<Node>,
    started: Vec<(String, bool)>,
}

impl Services for Fleet {
    fn present(&mut self) -> Result<Vec<String>, HostError> {
        Ok([
            "api",
            "ingest",
            "worker",
            "salt-rotator",
            "journal-pg-a",
            "journal-guard-a",
        ]
        .map(str::to_owned)
        .to_vec())
    }
    fn running(&mut self) -> Result<Vec<String>, HostError> {
        Ok(self.running.clone())
    }
    fn unclosed(&mut self) -> Result<Vec<String>, HostError> {
        Ok(self.running.iter().chain(&self.held).cloned().collect())
    }
    fn stop(&mut self, services: &[String]) -> Result<(), HostError> {
        self.running.retain(|running| !services.contains(running));
        self.held.retain(|held| !services.contains(held));
        self.stopped.extend_from_slice(services);
        if let Some(node) = self.disconnect_on_stop.take() {
            node.clear_marker(SESSION)?;
        }
        Ok(())
    }
    fn start(&mut self, service: &str, recreate: bool) -> Result<(), HostError> {
        self.started.push((service.to_owned(), recreate));
        Ok(())
    }
}

/// One node's services seen by a session task and by the one-shot steps
/// at once.
#[derive(Clone, Default)]
struct SharedFleet(Arc<Mutex<Fleet>>);

impl SharedFleet {
    fn running(services: &[&str]) -> Self {
        Self(Arc::new(Mutex::new(Fleet {
            running: services.iter().map(|&service| service.to_owned()).collect(),
            ..Fleet::default()
        })))
    }

    fn fleet(&self) -> std::sync::MutexGuard<'_, Fleet> {
        self.0.lock().expect("fleet")
    }
}

impl Services for SharedFleet {
    fn present(&mut self) -> Result<Vec<String>, HostError> {
        self.fleet().present()
    }
    fn running(&mut self) -> Result<Vec<String>, HostError> {
        self.fleet().running()
    }
    fn unclosed(&mut self) -> Result<Vec<String>, HostError> {
        self.fleet().unclosed()
    }
    fn stop(&mut self, services: &[String]) -> Result<(), HostError> {
        self.fleet().stop(services)
    }
    fn start(&mut self, service: &str, recreate: bool) -> Result<(), HostError> {
        self.fleet().start(service, recreate)
    }
}

pub(super) fn node(scratch: &Scratch, profile: &str) -> Result<Node, HostError> {
    let profiles = scratch.0.join("compose-profiles");
    fs::write(&profiles, profile).expect("profiles");
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o644)).expect("mode");
    let slot_dir = scratch.0.join("journal").join("slot_a");
    fs::create_dir_all(slot_dir.join("pgdata").join("base")).expect("pgdata");
    fs::write(slot_dir.join("pgdata").join("PG_VERSION"), "17\n").expect("pg version");
    // journal-init creates the lock as the slot's account; root never does.
    fs::write(slot_dir.join("host.lock"), "").expect("host.lock");
    let paths = paths(scratch, profiles);
    for dir in [paths.state_root.clone(), paths.state_root.join("slot_a")] {
        fs::create_dir_all(&dir).expect("state dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("state mode");
    }
    Node::load(&paths)
}

/// Root's own `node-environment` file on the scratch node.
pub(super) fn say_environment(scratch: &Scratch, text: &str) {
    let path = scratch.0.join("node-environment");
    fs::write(&path, text).expect("environment");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("mode");
}

/// The scratch node's paths; the profiles file belongs to whoever runs
/// the test, standing in for root.
fn paths(scratch: &Scratch, profiles: std::path::PathBuf) -> NodePaths {
    let root = fs::metadata(&scratch.0).expect("scratch").uid();
    NodePaths {
        root,
        state_root: scratch.0.join("state"),
        slot_owners: SlotOwners {
            slot_a: root,
            slot_b: root,
        },
        profiles,
        journal_root: scratch.0.join("journal"),
    }
}

/// A live session of `operation` on the node, and the operator's proxy.
async fn session_of(
    node: &Node,
    operation: Uuid,
) -> (NodeRecords, tokio::task::JoinHandle<Result<(), HostError>>) {
    session_with(node, operation, SharedFleet::default()).await
}

/// A live session whose node runs `fleet`.
async fn session_with(
    node: &Node,
    operation: Uuid,
    mut fleet: SharedFleet,
) -> (NodeRecords, tokio::task::JoinHandle<Result<(), HostError>>) {
    let (operator, host) = tokio::io::duplex(64 * 1024);
    let (host_read, mut host_write) = tokio::io::split(host);
    let served = node.clone();
    let server = tokio::spawn(async move {
        let mut reader = BufReader::new(host_read);
        let deadline = tokio::time::Instant::now() + SESSION_LIMIT;
        session::serve(
            &served,
            Slot::A,
            operation,
            &mut fleet,
            &mut reader,
            &mut host_write,
            deadline,
        )
        .await
    });
    let (read, write) = tokio::io::split(operator);
    let records = NodeRecords::over(Box::new(read), Box::new(write), None, Slot::A, operation)
        .await
        .expect("ready");
    (records, server)
}

#[test]
fn the_step_line_comes_from_the_forced_command_or_the_arguments() {
    let ssh = ["--ssh".to_owned()];
    assert_eq!(
        step_line(&ssh, Some("close-pools --operation x")),
        Ok("close-pools --operation x".to_owned())
    );
    assert_eq!(
        step_line(&ssh, None),
        Err(HostError::Usage("ssh_command_missing"))
    );
    assert_eq!(step_line(&[], None), Err(HostError::Usage("step_missing")));
    let words = ["wipe-slot", "--slot", "slot_a"].map(str::to_owned);
    assert_eq!(
        step_line(&words, None),
        Ok("wipe-slot --slot slot_a".to_owned())
    );
}

#[test]
fn the_node_knows_its_one_slot_and_refuses_the_other() {
    let scratch = Scratch::new("host-node");
    let own = node(&scratch, "journal-a\n").expect("slot a");
    assert_eq!(own.slot, Slot::A);
    assert_eq!(
        own.own(Slot::B),
        Err(HostError::Refused("slot_not_on_this_node"))
    );
    for garbage in ["journal-c\n", "journal-a journal-b\n", ""] {
        assert!(node(&scratch, garbage).is_err(), "{garbage:?}");
    }
    let profiles = scratch.0.join("compose-profiles");
    fs::write(&profiles, "journal-a\n").expect("profiles");
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o666)).expect("mode");
    let mut paths = paths(&scratch, profiles.clone());
    assert!(
        Node::load(&paths).is_err(),
        "a writable profile file is not trusted"
    );
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o644)).expect("mode");
    assert!(Node::load(&paths).is_ok());
    paths.root = paths.root.wrapping_add(1);
    assert_eq!(
        Node::load(&paths).map(|node| node.slot),
        Err(HostError::Refused("node_slot_unknown")),
        "a profile file of another owner is not trusted"
    );
    let mut fleet = Fleet::default();
    assert_eq!(
        run_step(&own, &mut fleet, NodeStep::Wipe(Slot::B), REJOIN),
        Err(HostError::Refused("slot_not_on_this_node"))
    );
    for foreign in [
        NodeStep::Basebackup {
            slot: Slot::B,
            source: Slot::A,
        },
        NodeStep::RejoinSession(Slot::B),
    ] {
        assert_eq!(
            run_step(&own, &mut fleet, foreign, REJOIN),
            Err(HostError::Refused("slot_not_on_this_node")),
            "{foreign:?}"
        );
    }
    assert!(fleet.stopped.is_empty(), "nothing ran for another slot");
    assert_eq!(
        run_step(&own, &mut fleet, NodeStep::OpenIngest, REJOIN),
        Err(HostError::Refused("node_not_active_writer"))
    );
}

#[tokio::test]
async fn only_this_rejoins_retired_slot_is_wiped_and_never_the_active_writer() {
    let scratch = Scratch::new("host-wipe");
    let node = node(&scratch, "journal-a\n").expect("node");
    node.store()
        .lock()
        .expect("lock")
        .replace(&writer(Slot::A, 11))
        .expect("active");
    let mut fleet = SharedFleet::running(&["journal-pg-a", "journal-guard-a", "ingest"]);
    let wipe = NodeStep::Wipe(Slot::A);
    assert_eq!(
        run_step(&node, &mut fleet, wipe, REJOIN),
        Err(HostError::Refused("rejoin_session_absent"))
    );

    let (records, server) = session_with(&node, REJOIN, fleet.clone()).await;
    assert_eq!(node.marker(SESSION), Ok(Some(REJOIN)));
    let active = records.read_record().await.expect("read").expect("record");
    assert_eq!(active.state, State::Active);
    assert_eq!(
        run_step(&node, &mut fleet, wipe, REJOIN),
        Err(HostError::Refused("slot_is_active_writer"))
    );
    assert_eq!(
        run_step(&node, &mut fleet, wipe, id(0x78)),
        Err(HostError::Refused("rejoin_session_of_another_operation"))
    );
    let eligible = HostRecord {
        slot: Slot::A,
        ..candidate()
    };
    assert_eq!(
        records.replace_record(&eligible).await,
        Err(AllocatorError::Record("active_record_kept"))
    );
    let retired = HostRecord {
        state: State::Retired,
        ..active
    };
    // The writer is closed first, on the node's own evidence (F1).
    run_step(&node, &mut fleet, NodeStep::StopWriters(Slot::A), REJOIN).expect("stop writers");
    assert_eq!(node.marker(CLOSED), Ok(Some(REJOIN)));
    records.replace_record(&retired).await.expect("retire");
    assert_eq!(node.marker(RETIRED), Ok(Some(REJOIN)));

    let stopped_before = fleet.fleet().stopped.len();
    let line = run_step(&node, &mut fleet, wipe, REJOIN).expect("wipe");
    assert!(line.contains("\"step\":\"wipe-slot\""), "{line}");
    assert_eq!(node.marker(WIPED), Ok(Some(REJOIN)));
    assert!(node.pgdata_is_empty().expect("pgdata"));
    assert_eq!(records.read_record().await, Ok(None));
    assert_eq!(
        fleet.fleet().stopped[stopped_before..],
        ["journal-guard-a".to_owned(), "journal-pg-a".to_owned()],
        "the wipe stops the slot only"
    );
    // A rerun of the same wipe resumes; the base backup is checked, then
    // refused until the replication login exists (R-14).
    assert!(run_step(&node, &mut fleet, wipe, REJOIN).is_ok());
    let basebackup = NodeStep::Basebackup {
        slot: Slot::A,
        source: Slot::B,
    };
    assert_eq!(
        run_step(&node, &mut fleet, basebackup, REJOIN),
        Err(HostError::Refused("replication_login_missing"))
    );

    drop(records);
    assert_eq!(server.await.expect("server"), Ok(()));
    assert_eq!(
        node.marker(SESSION),
        Ok(None),
        "the session marker goes with the lock"
    );
    assert_eq!(
        run_step(&node, &mut fleet, basebackup, REJOIN),
        Err(HostError::Refused("rejoin_session_absent"))
    );
}

#[tokio::test]
async fn a_lost_session_refuses_the_run_and_says_whether_it_wrote() {
    let scratch = Scratch::new("host-lost");
    let node = node(&scratch, "journal-a\n").expect("node");
    node.store()
        .lock()
        .expect("lock")
        .replace(&writer(Slot::A, 11))
        .expect("active");
    let (records, server) = session_of(&node, REJOIN).await;
    server.abort();
    let _ = server.await;
    let lost = records.read_record().await;
    assert_eq!(
        lost,
        Err(AllocatorError::Record("host_record_session_lost"))
    );
    let stopped = crate::fencing::Stopped::from(lost.expect_err("lost"));
    assert!(
        stopped.is_closed(),
        "a dropped session is no retry: {stopped:?}"
    );

    let (records, server) = session_of(&node, REJOIN).await;
    let busy = session_of_busy(&node).await;
    assert_eq!(
        busy,
        Err(crate::fencing::Stopped::Retry("host_record_busy"))
    );
    let retired = HostRecord {
        state: State::Retired,
        ..writer(Slot::A, 11)
    };
    node.set_marker(CLOSED, REJOIN).expect("closed");
    records.replace_record(&retired).await.expect("retire");
    server.abort();
    let _ = server.await;
    let lost = records.read_record().await;
    assert_eq!(
        lost,
        Err(AllocatorError::Record(
            "host_record_session_lost_after_write"
        ))
    );
    assert!(crate::fencing::Stopped::from(lost.expect_err("lost")).is_closed());
}

async fn session_of_busy(node: &Node) -> Result<(), crate::fencing::Stopped> {
    let (operator, host) = tokio::io::duplex(4096);
    let (host_read, mut host_write) = tokio::io::split(host);
    let served = node.clone();
    let server = tokio::spawn(async move {
        let mut reader = BufReader::new(host_read);
        let deadline = tokio::time::Instant::now() + SESSION_LIMIT;
        session::serve(
            &served,
            Slot::A,
            REJOIN,
            &mut Fleet::default(),
            &mut reader,
            &mut host_write,
            deadline,
        )
        .await
    });
    let (read, write) = tokio::io::split(operator);
    let opened = NodeRecords::over(Box::new(read), Box::new(write), None, Slot::A, REJOIN).await;
    assert_eq!(
        server.await.expect("server"),
        Err(HostError::Retry("host_record_busy"))
    );
    opened.map(drop)
}

/// What the operator's ssh sends is what the forced command accepts, for
/// every step, the session count included: it names the real operation,
/// and the nil one the count once sent is refused (review of S19c, 1).
#[test]
fn the_forced_command_accepts_exactly_the_operators_lines() {
    use crate::fencing::node::{NodeTarget, NodeTargets, SshNodes};
    let target = NodeTarget {
        address: std::net::Ipv4Addr::new(192, 0, 2, 10),
        incarnation: id(0xa1),
    };
    let nodes = SshNodes::new(
        Some("test"),
        NodeTargets {
            environment: "test".to_owned(),
            slot_a: target,
            slot_b: target,
            state_dir: "/var/lib/op".into(),
        },
    )
    .expect("test channel");
    let ssh = ["--ssh".to_owned()];
    for step in [
        NodeStep::WriterSessions,
        NodeStep::RecoveryQuiet(Slot::A),
        NodeStep::StopWriters(Slot::A),
        NodeStep::Promote(Slot::A),
        NodeStep::ClusterStatus(Slot::B),
        NodeStep::HostRecord(Slot::A),
        NodeStep::Wipe(Slot::A),
        NodeStep::RejoinSession(Slot::B),
    ] {
        let argv = nodes.argv(Slot::A, step, REJOIN);
        let sent = argv.last().expect("step line");
        let line = step_line(&ssh, Some(sent)).expect("forced command");
        assert_eq!(NodeStep::parse(&line), Ok((step, REJOIN)), "{line}");
    }
    let nil = NodeStep::WriterSessions.line(Uuid::nil());
    assert_eq!(
        NodeStep::parse(&nil),
        Err("step_operation_invalid"),
        "the nil operation is no step"
    );
}

#[tokio::test]
async fn a_linked_pgdata_is_never_wiped() {
    let scratch = Scratch::new("host-link");
    let node = node(&scratch, "journal-a\n").expect("node");
    let elsewhere = scratch.0.join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("elsewhere");
    fs::write(elsewhere.join("keep"), "x").expect("keep");
    fs::remove_dir_all(node.pgdata()).expect("pgdata");
    std::os::unix::fs::symlink(&elsewhere, node.pgdata()).expect("link");
    node.store()
        .lock()
        .expect("lock")
        .replace(&writer(Slot::A, 11))
        .expect("active");
    let (records, server) = session_of(&node, REJOIN).await;
    let retired = HostRecord {
        state: State::Retired,
        ..writer(Slot::A, 11)
    };
    node.set_marker(CLOSED, REJOIN).expect("closed");
    records.replace_record(&retired).await.expect("retire");
    let mut fleet = Fleet::default();
    assert_eq!(
        run_step(&node, &mut fleet, NodeStep::Wipe(Slot::A), REJOIN),
        Err(HostError::Refused("slot_dir_not_a_directory"))
    );
    assert!(elsewhere.join("keep").exists(), "nothing behind the link");
    drop(records);
    assert_eq!(server.await.expect("server"), Ok(()));
}

#[test]
fn the_session_count_never_treats_an_absent_or_unsafe_socket_as_drained() {
    let scratch = Scratch::new("host-count");
    let node = node(&scratch, "journal-a\n").expect("node");
    let count = || {
        run_step(
            &node,
            &mut Fleet::default(),
            NodeStep::WriterSessions,
            REJOIN,
        )
    };
    let absent = Err(HostError::Retry("journal_socket_missing"));
    let refused = Err(HostError::Refused("journal_socket_untrusted"));
    assert_eq!(count(), absent);
    fs::create_dir_all(node.socket_dir()).expect("socket dir");
    assert_eq!(count(), absent);
    let path = node.socket_dir().join(".s.PGSQL.5432");
    fs::write(&path, "0").expect("regular file");
    assert_eq!(count(), refused);
    fs::remove_file(&path).expect("remove");
    std::os::unix::fs::symlink("/no/such/socket", &path).expect("link");
    assert_eq!(count(), refused);
    let _held = node.changing_slot().expect("lock");
    assert_eq!(count(), Err(HostError::Retry("slot_change_busy")));
}

#[tokio::test]
async fn the_record_session_cannot_claim_another_operations_transition() {
    use crate::restore::core::host_record::{activate, consume, retire};
    let scratch = Scratch::new("host-identity");
    let node = node(&scratch, "journal-a").expect("node");
    let (records, server) = session_of(&node, REJOIN).await;
    let eligible = HostRecord {
        slot: Slot::A,
        ..candidate()
    };
    let other = id(0x78);
    let refused = Err(AllocatorError::Record("host_record_transition_refused"));
    records.replace_record(&eligible).await.expect("eligible");
    let wrong = consume(&eligible, other).expect("other operation");
    assert_eq!(records.replace_record(&wrong).await, refused);
    let consuming = consume(&eligible, REJOIN).expect("consuming");
    let active = activate(&consuming, REJOIN, id(91)).expect("active");
    let retired = retire(&active).expect("retired");
    assert_eq!(records.replace_record(&active).await, refused);
    node.set_marker(CLOSED, REJOIN).expect("closed");
    for record in [&consuming, &active, &retired] {
        records.replace_record(record).await.expect("advance");
        records.replace_record(record).await.expect("exact retry");
    }
    drop(records);
    assert_eq!(server.await.expect("server"), Ok(()));
    let (records, server) = session_of(&node, other).await;
    assert_eq!(records.replace_record(&retired).await, refused);
    assert_eq!(node.marker(RETIRED), Ok(Some(REJOIN)));
    let mut fleet = Fleet::default();
    assert_eq!(
        run_step(&node, &mut fleet, NodeStep::Wipe(Slot::A), other),
        Err(HostError::Refused("slot_not_retired_by_operation"))
    );
    assert!(fleet.stopped.is_empty());
    drop(records);
    assert_eq!(server.await.expect("server"), Ok(()));
}

#[tokio::test]
async fn a_disconnected_rejoin_never_destroys_pgdata() {
    use crate::restore::core::host_record::retire;
    let scratch = Scratch::new("host-disconnected");
    let node = node(&scratch, "journal-a").expect("node");
    let active = writer(Slot::A, 11);
    node.store()
        .lock()
        .expect("lock")
        .replace(&active)
        .expect("record");
    let (records, server) = session_of(&node, REJOIN).await;
    node.set_marker(CLOSED, REJOIN).expect("closed");
    records
        .replace_record(&retire(&active).expect("retire"))
        .await
        .expect("retired");
    let wipe = NodeStep::Wipe(Slot::A);
    let mut fleet = Fleet {
        disconnect_on_stop: Some(node.clone()),
        ..Fleet::default()
    };
    assert!(matches!(
        run_step(&node, &mut fleet, wipe, REJOIN),
        Err(HostError::Refused(_))
    ));
    assert!(!fleet.stopped.is_empty());
    assert!(node.pgdata().join("PG_VERSION").exists());
    drop(records);
    assert_eq!(server.await.expect("server"), Ok(()));

    // An unclean session exit may leave a marker. A different process
    // holding host.lock must never make that marker live again.
    node.set_marker(SESSION, REJOIN).expect("stale marker");
    let _local_lock = node.store().lock().expect("local lock");
    let mut fleet = Fleet::default();
    assert_eq!(
        run_step(&node, &mut fleet, wipe, REJOIN),
        Err(HostError::Refused("rejoin_session_absent"))
    );
    assert!(fleet.stopped.is_empty());
    assert!(node.pgdata().join("PG_VERSION").exists());
}

#[tokio::test]
async fn an_expired_session_refuses_even_an_already_buffered_write() {
    use crate::fencing::record_wire::{Request, write_frame};
    let scratch = Scratch::new("host-deadline");
    let node = node(&scratch, "journal-a").expect("node");
    let record = HostRecord {
        slot: Slot::A,
        ..candidate()
    };
    let request = Request::Replace {
        record: String::from_utf8(record.encode()).expect("encoding"),
    };
    let mut buffer = Vec::new();
    write_frame(&mut buffer, &request).await.expect("frame");
    let result = session::serve(
        &node,
        Slot::A,
        REJOIN,
        &mut Fleet::default(),
        &mut buffer.as_slice(),
        &mut tokio::io::sink(),
        tokio::time::Instant::now(),
    )
    .await;
    assert_eq!(result, Err(HostError::Retry("rejoin_session_deadline")));
    assert_eq!(node.record(), Ok(None));
    assert_eq!(node.marker(SESSION), Ok(None));
}

#[test]
fn the_promoted_writer_opens_only_for_its_own_operation_under_lock() {
    let scratch = Scratch::new("host-open");
    let node = node(&scratch, "journal-a").expect("node");
    let active = writer(Slot::A, 11);
    let operation = active.operation.expect("promotion");
    node.store()
        .lock()
        .expect("lock")
        .replace(&active)
        .expect("record");
    let mut fleet = Fleet::default();
    let steps = [
        NodeStep::OpenIngest,
        NodeStep::StartSaltRotator,
        NodeStep::OpenApi,
    ];
    for step in steps {
        assert_eq!(
            run_step(&node, &mut fleet, step, id(0x99)),
            Err(HostError::Refused("node_promotion_mismatch"))
        );
    }
    let changing = node.changing_slot().expect("another change");
    for step in steps {
        assert_eq!(
            run_step(&node, &mut fleet, step, operation),
            Err(HostError::Retry("slot_change_busy"))
        );
    }
    assert!(fleet.started.is_empty());
    drop(changing);
    node.set_marker(CLOSED, operation).expect("closed");
    for step in steps {
        run_step(&node, &mut fleet, step, operation).expect("open");
    }
    assert_eq!(
        node.marker(CLOSED),
        Ok(None),
        "an opened writer voids the proof"
    );
    assert_eq!(
        fleet.started,
        [
            ("ingest".to_owned(), false),
            ("salt-rotator".to_owned(), false),
            ("api".to_owned(), true)
        ]
    );
}

#[test]
fn the_installed_host_refuses_the_choice_drill_command() {
    let scratch = Scratch::new(&Uuid::new_v4().simple().to_string());
    let node = node(&scratch, "journal-a\n").expect("node");
    for slot in [Slot::A, Slot::B] {
        let mut fleet = Fleet::default();
        assert_eq!(
            run_step(&node, &mut fleet, NodeStep::RecoveryChoice(slot), REJOIN),
            Err(HostError::Refused("ledger_choice_stand_only"))
        );
        assert!(fleet.started.is_empty() && fleet.stopped.is_empty());
    }
}
