//! The node steps of 4-08 P3a package B on a scratch node: `promote`
//! (status first, every precondition before any command, a rerun after a
//! crash at any point), `cluster-status`, `host-record`, the slot of
//! `stop-writers` / `close-services` (D4), and the reviewer's items 1-3.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::{Fleet, REJOIN, node, say_environment, session_of};
use crate::fencing::fake::{Scratch, candidate, id, writer};
use crate::fencing::node_step::{ClusterAnswer, NodeStep, RecordAnswer};
use crate::fencing::record_session::NodeRecords;
use crate::host::node::CLOSED;
use crate::host::recovery_hold::RecoveryHold;
use crate::host::services::Cluster;
use crate::host::{COMPOSE_MARGIN, HostError, Node, Services, run_step, session};
use crate::restore::core::host_record::{HostRecord, HostRecords as _, Slot, consume};
use metrilark_ingestion::budget_sampler::seed::Closed;

const SYSTEM: u64 = 7_300_000_000_000_000_001;

fn listing(in_recovery: bool, timeline: u32) -> String {
    let state = if in_recovery {
        "in archive recovery"
    } else {
        "in production"
    };
    format!(
        "pg_control version number:            1800\n\
         Database system identifier:           {SYSTEM}\n\
         Database cluster state:               {state}\n\
         Latest checkpoint's TimeLineID:       {timeline}\n\
         Latest checkpoint's PrevTimeLineID:   {timeline}\n"
    )
}

/// The node's clusters and services as `promote` and `cluster-status`
/// see them; a promote takes effect in the control file unless `lagging`.
struct Pg {
    fleet: Fleet,
    journal_in_recovery: bool,
    control_in_recovery: bool,
    lagging: bool,
    promoted: Vec<Cluster>,
    listing: Option<String>,
}

impl Pg {
    fn standby() -> Self {
        Self {
            fleet: Fleet {
                running: ["journal-pg-a", "control-pg"].map(str::to_owned).to_vec(),
                ..Fleet::default()
            },
            journal_in_recovery: true,
            control_in_recovery: true,
            lagging: false,
            promoted: Vec::new(),
            listing: None,
        }
    }
}

impl Services for Pg {
    fn present(&mut self) -> Result<Vec<String>, HostError> {
        self.fleet.present()
    }
    fn running(&mut self) -> Result<Vec<String>, HostError> {
        self.fleet.running()
    }
    fn unclosed(&mut self) -> Result<Vec<String>, HostError> {
        self.fleet.unclosed()
    }
    fn stop(&mut self, services: &[String]) -> Result<(), HostError> {
        self.fleet.stop(services)
    }
    fn start(&mut self, service: &str, recreate: bool) -> Result<(), HostError> {
        self.fleet.start(service, recreate)
    }
    fn control_data(&mut self, cluster: Cluster) -> Result<String, HostError> {
        if let Some(listing) = &self.listing {
            return Ok(listing.clone());
        }
        Ok(match cluster {
            Cluster::Journal(_) => listing(self.journal_in_recovery, 1),
            Cluster::Control => listing(self.control_in_recovery, 1),
        })
    }
    fn promote(&mut self, cluster: Cluster) -> Result<(), HostError> {
        self.promoted.push(cluster);
        if !self.lagging {
            match cluster {
                Cluster::Journal(_) => self.journal_in_recovery = false,
                Cluster::Control => self.control_in_recovery = false,
            }
        }
        Ok(())
    }
}

/// A scratch node of slot a whose record a live session of `REJOIN` has
/// made `consuming` for `REJOIN`, its writers closed by `REJOIN`.
async fn consuming(
    name: &str,
) -> (
    Scratch,
    Node,
    NodeRecords,
    tokio::task::JoinHandle<Result<(), HostError>>,
) {
    let scratch = Scratch::new(name);
    let node = node(&scratch, "journal-a\n").expect("node");
    let (records, server) = session_of(&node, REJOIN).await;
    let eligible = HostRecord {
        slot: Slot::A,
        ..candidate()
    };
    records.replace_record(&eligible).await.expect("eligible");
    let record = consume(&eligible, REJOIN).expect("consume");
    records.replace_record(&record).await.expect("consuming");
    node.set_marker(CLOSED, REJOIN).expect("closed");
    (scratch, node, records, server)
}

const PROMOTE: NodeStep = NodeStep::Promote(Slot::A);

fn promote(node: &Node, pg: &mut Pg, operation: Uuid) -> Result<String, HostError> {
    run_step(node, pg, PROMOTE, operation)
}

#[tokio::test]
async fn promote_runs_both_clusters_once_and_answers_its_done_line() {
    let (_scratch, node, records, server) = consuming("promote-happy").await;
    let mut pg = Pg::standby();
    let line = promote(&node, &mut pg, REJOIN).expect("promoted");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).expect("json"),
        serde_json::json!({
            "step": "promote", "slot": "slot_a", "operation": REJOIN, "done": true
        })
    );
    assert_eq!(pg.promoted, [Cluster::Journal(Slot::A), Cluster::Control]);
    // Repeated: status first, nothing promoted again, the same answer.
    assert_eq!(promote(&node, &mut pg, REJOIN), Ok(line));
    assert_eq!(pg.promoted.len(), 2);
    drop(records);
    assert_eq!(server.await.expect("server"), Ok(()));
}

/// A crash after the journal's promotion and before control-pg's: the
/// rerun promotes only what is left. A promote whose control file does not
/// yet say so is a retry, and its rerun does not promote again.
#[tokio::test]
async fn a_rerun_after_a_crash_finishes_only_what_is_left() {
    let (_scratch, node, records, server) = consuming("promote-crash").await;
    let mut pg = Pg {
        journal_in_recovery: false,
        ..Pg::standby()
    };
    promote(&node, &mut pg, REJOIN).expect("promoted");
    assert_eq!(pg.promoted, [Cluster::Control]);

    let mut pg = Pg {
        lagging: true,
        ..Pg::standby()
    };
    assert_eq!(
        promote(&node, &mut pg, REJOIN),
        Err(HostError::Retry("journal_not_promoted"))
    );
    pg.lagging = false;
    pg.journal_in_recovery = false;
    promote(&node, &mut pg, REJOIN).expect("finished");
    assert_eq!(pg.promoted, [Cluster::Journal(Slot::A), Cluster::Control]);

    // control-pg down after the journal's promotion: a retry, then the rest.
    let mut pg = Pg::standby();
    pg.fleet.running.retain(|service| service != "control-pg");
    assert_eq!(
        promote(&node, &mut pg, REJOIN),
        Err(HostError::Retry("control_plane_not_running"))
    );
    assert_eq!(pg.promoted, [Cluster::Journal(Slot::A)]);
    pg.fleet.running.push("control-pg".to_owned());
    promote(&node, &mut pg, REJOIN).expect("finished");
    assert_eq!(pg.promoted, [Cluster::Journal(Slot::A), Cluster::Control]);
    drop(records);
    assert_eq!(server.await.expect("server"), Ok(()));
}

/// Every precondition refuses before any command runs.
#[tokio::test]
async fn promote_refuses_before_anything_runs() {
    let (_scratch, node, records, server) = consuming("promote-refusals").await;
    let check = |node: &Node, mut pg: Pg, step, operation, expected: HostError| {
        assert_eq!(run_step(node, &mut pg, step, operation), Err(expected));
        assert!(pg.promoted.is_empty(), "{expected:?}");
        assert!(pg.fleet.stopped.is_empty(), "{expected:?}");
    };
    check(
        &node,
        Pg::standby(),
        NodeStep::Promote(Slot::B),
        REJOIN,
        HostError::Refused("slot_not_on_this_node"),
    );
    let change = node.changing_slot().expect("another change");
    check(
        &node,
        Pg::standby(),
        PROMOTE,
        REJOIN,
        HostError::Retry("slot_change_busy"),
    );
    drop(change);
    check(
        &node,
        Pg::standby(),
        PROMOTE,
        id(0x78),
        HostError::Refused("rejoin_session_of_another_operation"),
    );
    for marker in [Some(id(0x78)), None] {
        match marker {
            Some(other) => node.set_marker(CLOSED, other).expect("other"),
            None => node.clear_marker(CLOSED).expect("cleared"),
        }
        check(
            &node,
            Pg::standby(),
            PROMOTE,
            REJOIN,
            HostError::Refused("writers_not_closed_by_operation"),
        );
    }
    node.set_marker(CLOSED, REJOIN).expect("closed");
    for writer in ["ingest", "journal-guard-a"] {
        let mut pg = Pg::standby();
        pg.fleet.held.push(writer.to_owned());
        check(
            &node,
            pg,
            PROMOTE,
            REJOIN,
            HostError::Retry("writers_still_running"),
        );
    }
    let mut pg = Pg::standby();
    pg.fleet.running.clear();
    check(
        &node,
        pg,
        PROMOTE,
        REJOIN,
        HostError::Retry("journal_not_running"),
    );
    drop(records);
    assert_eq!(server.await.expect("server"), Ok(()));
    check(
        &node,
        Pg::standby(),
        PROMOTE,
        REJOIN,
        HostError::Refused("rejoin_session_absent"),
    );
}

/// Only a `consuming` record of this operation on this slot is promoted:
/// never an active, eligible or retired one, nor another operation's.
#[tokio::test]
async fn promote_needs_the_record_consuming_for_this_operation() {
    let scratch = Scratch::new("promote-record");
    let node = node(&scratch, "journal-a\n").expect("node");
    let eligible = HostRecord {
        slot: Slot::A,
        ..candidate()
    };
    let other = HostRecord {
        operation: Some(id(0x78)),
        ..consume(&eligible, id(0x78)).expect("other")
    };
    let active = writer(Slot::A, 11);
    let retired = HostRecord {
        state: crate::restore::core::host_record::State::Retired,
        ..active.clone()
    };
    for record in [
        None,
        Some(eligible),
        Some(other),
        Some(active),
        Some(retired),
    ] {
        if let Some(record) = &record {
            node.store()
                .lock()
                .expect("lock")
                .replace(record)
                .expect("record");
        }
        let (records, server) = session_of(&node, REJOIN).await;
        node.set_marker(CLOSED, REJOIN).expect("closed");
        let mut pg = Pg::standby();
        assert_eq!(
            promote(&node, &mut pg, REJOIN),
            Err(HostError::Refused("node_not_consuming_for_operation")),
            "{record:?}"
        );
        assert!(pg.promoted.is_empty());
        drop(records);
        assert_eq!(server.await.expect("server"), Ok(()));
    }
}

fn pg_wal(node: &Node) -> std::path::PathBuf {
    let wal = node.pgdata().join("pg_wal");
    fs::create_dir_all(&wal).expect("pg_wal");
    wal
}

fn status(node: &Node, pg: &mut Pg, slot: Slot) -> Result<ClusterAnswer, HostError> {
    run_step(node, pg, NodeStep::ClusterStatus(slot), REJOIN).map(|line| {
        assert!(line.len() <= 4096, "{line}");
        serde_json::from_str(&line).expect("cluster answer")
    })
}

#[test]
fn cluster_status_reads_the_control_file_and_the_newest_history() {
    let scratch = Scratch::new("cluster-status");
    let node = node(&scratch, "journal-a\n").expect("node");
    let wal = pg_wal(&node);
    let mut pg = Pg::standby();
    let first = status(&node, &mut pg, Slot::A).expect("status");
    assert_eq!(
        first,
        ClusterAnswer {
            step: "cluster-status".to_owned(),
            slot: "slot_a".to_owned(),
            operation: REJOIN,
            peer_service: "metrilark-journal-a".to_owned(),
            system_identifier: SYSTEM,
            in_recovery: true,
            timeline: 1,
            fork_lsn: None,
            control_plane_in_recovery: true,
        }
    );
    fs::write(
        wal.join("00000002.history"),
        "1\t0/3000000\tno recovery target specified\n",
    )
    .expect("history 2");
    fs::write(
        wal.join("0000000A.history"),
        "1\t0/3000000\tno recovery target specified\n\n9\t2A/B00000A0\tbefore 2026\n",
    )
    .expect("history 10");
    fs::write(wal.join("00000003.partial"), "x").expect("noise");
    pg.journal_in_recovery = false;
    let promoted = status(&node, &mut pg, Slot::A).expect("status");
    assert_eq!(
        (promoted.in_recovery, promoted.timeline, promoted.fork_lsn),
        (false, 10, Some("2A/B00000A0".to_owned()))
    );
    assert!(pg.promoted.is_empty() && pg.fleet.stopped.is_empty());
}

#[test]
fn cluster_status_refuses_another_slot_an_untrusted_pgdata_or_an_unreadable_file() {
    let scratch = Scratch::new("cluster-refusals");
    let node = node(&scratch, "journal-a\n").expect("node");
    let wal = pg_wal(&node);
    let mut pg = Pg::standby();
    assert_eq!(
        status(&node, &mut pg, Slot::B),
        Err(HostError::Refused("slot_not_on_this_node"))
    );
    for broken in [
        "Database cluster state: in crash recovery\n".to_owned(),
        listing(true, 1).replace("TimeLineID:       1", "TimeLineID:       +1"),
        format!("{}{}", listing(true, 1), listing(true, 1)),
        String::new(),
    ] {
        pg.listing = Some(broken);
        assert_eq!(
            status(&node, &mut pg, Slot::A),
            Err(HostError::Retry("control_file_unreadable"))
        );
    }
    pg.listing = None;
    fs::write(wal.join("00000002.history"), "garbage\n").expect("history");
    assert_eq!(
        status(&node, &mut pg, Slot::A),
        Err(HostError::Retry("control_file_unreadable"))
    );
    fs::remove_file(wal.join("00000002.history")).expect("remove");
    std::os::unix::fs::symlink("/etc/hosts", wal.join("00000002.history")).expect("link");
    assert_eq!(
        status(&node, &mut pg, Slot::A),
        Err(HostError::Refused("pgdata_untrusted"))
    );
    let elsewhere = scratch.0.join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("elsewhere");
    fs::remove_dir_all(node.pgdata()).expect("pgdata");
    std::os::unix::fs::symlink(&elsewhere, node.pgdata()).expect("link");
    assert_eq!(
        status(&node, &mut pg, Slot::A),
        Err(HostError::Refused("pgdata_untrusted"))
    );
}

#[test]
fn host_record_answers_the_record_of_its_own_slot_only() {
    let scratch = Scratch::new("host-record");
    let node = node(&scratch, "journal-a\n").expect("node");
    let read = |slot| {
        run_step(
            &node,
            &mut Fleet::default(),
            NodeStep::HostRecord(slot),
            REJOIN,
        )
        .map(|line| {
            assert!(line.len() <= 4096, "{line}");
            serde_json::from_str::<RecordAnswer>(&line).expect("record answer")
        })
    };
    assert_eq!(
        read(Slot::B),
        Err(HostError::Refused("slot_not_on_this_node"))
    );
    assert_eq!(read(Slot::A).expect("none").record, None);
    let active = writer(Slot::A, 11);
    node.store()
        .lock()
        .expect("lock")
        .replace(&active)
        .expect("record");
    let answer = read(Slot::A).expect("record");
    assert_eq!(
        (answer.step.as_str(), answer.slot.as_str()),
        ("host-record", "slot_a")
    );
    let text = answer.record.expect("record text");
    assert_eq!(HostRecord::decode(text.as_bytes()), Ok(active));
    fs::write(node.slot_dir.join("host.record"), "not a record").expect("corrupt");
    assert_eq!(
        read(Slot::A),
        Err(HostError::Refused("host_record_corrupt"))
    );
}

/// D4: a stop addressed to the other slot's node stops nothing and leaves
/// no proof of a close.
#[test]
fn the_stop_steps_refuse_another_slot_before_they_stop_anything() {
    let scratch = Scratch::new("stop-slot");
    let node = node(&scratch, "journal-a\n").expect("node");
    for step in [
        NodeStep::StopWriters(Slot::B),
        NodeStep::CloseServices(Slot::B),
    ] {
        let mut fleet = Fleet {
            running: vec!["ingest".to_owned(), "journal-guard-a".to_owned()],
            ..Fleet::default()
        };
        assert_eq!(
            run_step(&node, &mut fleet, step, REJOIN),
            Err(HostError::Refused("slot_not_on_this_node"))
        );
        assert!(fleet.stopped.is_empty(), "{step:?}");
        assert_eq!(node.marker(CLOSED), Ok(None));
    }
    for step in [
        NodeStep::StopWriters(Slot::A),
        NodeStep::CloseServices(Slot::A),
    ] {
        let mut fleet = Fleet {
            running: vec!["ingest".to_owned()],
            ..Fleet::default()
        };
        let line = run_step(&node, &mut fleet, step, REJOIN).expect("stopped");
        assert!(line.contains(r#""slot":"slot_a""#), "{line}");
        assert!(fleet.running.is_empty(), "{step:?}");
        assert!(fleet.stopped.contains(&"ingest".to_owned()), "{step:?}");
        assert_eq!(node.marker(CLOSED), Ok(Some(REJOIN)));
    }
}

/// Item 1: the environment file is read through one descriptor opened
/// without following a link, and every directory above it is checked.
#[test]
fn the_test_environment_is_read_from_a_trusted_file_only() {
    let scratch = Scratch::new("environment-gate");
    let node = node(&scratch, "journal-a\n").expect("node");
    let refused = Err(HostError::Refused("node_environment_not_test"));
    say_environment(&scratch, "test\n");
    assert_eq!(node.require_test_environment(), Ok(()));

    let path = scratch.0.join("node-environment");
    let real = scratch.0.join("real-environment");
    fs::rename(&path, &real).expect("move");
    std::os::unix::fs::symlink(&real, &path).expect("link");
    assert_eq!(
        node.require_test_environment(),
        refused,
        "a link is no file"
    );
    fs::remove_file(&path).expect("unlink");

    say_environment(&scratch, "test\n");
    fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o777)).expect("open dir");
    assert_eq!(
        node.require_test_environment(),
        refused,
        "a directory anyone may write to"
    );
    fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o755)).expect("dir");
    assert_eq!(node.require_test_environment(), Ok(()));
    let second = scratch.0.join("second-name");
    fs::hard_link(&path, &second).expect("hard link");
    assert_eq!(node.require_test_environment(), refused, "a hard link");
    fs::remove_file(&second).expect("unlink");
    assert_eq!(node.require_test_environment(), Ok(()));
    fs::write(&path, format!("test\n{}", " ".repeat(80))).expect("long");
    assert_eq!(node.require_test_environment(), refused, "too large");
}

/// Item 2: the CLI on the node takes the same gate as the ssh path, before
/// any lock.
#[test]
fn the_local_recovery_path_is_gated_before_any_lock() {
    let scratch = Scratch::new("local-gate");
    let node = node(&scratch, "journal-a\n").expect("node");
    assert_eq!(
        RecoveryHold::local(&node, Slot::A).map(drop),
        Err(Closed::Session)
    );
    drop(node.store().lock().expect("host.lock was never taken"));
    drop(node.changing_slot().expect("nor the slot-change lock"));
    say_environment(&scratch, "test\n");
    assert_eq!(
        RecoveryHold::local(&node, Slot::B).map(drop),
        Err(Closed::Session)
    );
    let held = RecoveryHold::local(&node, Slot::A).expect("gated hold");
    assert_eq!(
        RecoveryHold::local(&node, Slot::A).map(drop),
        Err(Closed::Conflict)
    );
    drop(held);
}

/// Item 3: the destroy ends within the wipe's budget, which is shorter
/// than a session's wait for it; cut short, it is a retry that leaves the
/// record, so the slot never looks free while PGDATA is half gone.
#[test]
fn a_destroy_past_its_deadline_keeps_the_record_and_retries() {
    assert!(
        NodeStep::Wipe(Slot::A)
            .deadline()
            .saturating_sub(COMPOSE_MARGIN)
            < session::SETTLE_LIMIT
    );
    let scratch = Scratch::new("destroy-deadline");
    let node = node(&scratch, "journal-a\n").expect("node");
    node.store()
        .lock()
        .expect("lock")
        .replace(&writer(Slot::A, 11))
        .expect("record");
    assert_eq!(
        node.destroy(Instant::now()),
        Err(HostError::Retry("wipe_incomplete"))
    );
    assert!(node.pgdata().join("PG_VERSION").exists());
    assert!(node.record().expect("read").is_some(), "the record stays");
    node.destroy(Instant::now() + Duration::from_secs(60))
        .expect("destroyed");
    assert!(node.pgdata_is_empty().expect("pgdata"));
    assert_eq!(node.record(), Ok(None));
}
