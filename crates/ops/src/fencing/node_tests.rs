//! The node step boundary: fixed command lines, the deployed refusal, and
//! the writers and rebuild adapters over a recorded channel.

use std::fs;
use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use uuid::Uuid;

use super::super::Stopped;
use super::super::drain::{Writers, WritersError};
use super::super::fake::{DEADLINES, Log, Operator, Scratch, fenced_node};
use super::super::rejoin::{SlotRebuild, WriterStop};
use super::{
    NodeChannel, NodeError, NodeRebuild, NodeStep, NodeStop, NodeTarget, NodeTargets, NodeWriters,
    SshNodes, answer, inherits_path, ssh_program,
};
use crate::restore::core::host_record::Slot;
use crate::restore::core::promote_actor::FenceReceipt;

const OPERATION: Uuid = Uuid::from_u128(0x50);
const FAILOVER: Uuid = Uuid::from_u128(0x40);

/// Answers per node, and the steps asked, in order.
struct Recorded {
    answers: [Result<String, NodeError>; 2],
    asked: Vec<(Slot, NodeStep)>,
    operations: Vec<Uuid>,
}

impl NodeChannel for Recorded {
    async fn run(
        &mut self,
        node: Slot,
        step: NodeStep,
        operation: Uuid,
    ) -> Result<String, NodeError> {
        self.asked.push((node, step));
        self.operations.push(operation);
        self.answers[usize::from(node == Slot::B)].clone()
    }
}

fn channel(a: Result<&str, NodeError>, b: Result<&str, NodeError>) -> Recorded {
    Recorded {
        answers: [a.map(str::to_owned), b.map(str::to_owned)],
        asked: Vec::new(),
        operations: Vec::new(),
    }
}

fn targets(environment: &str, state_dir: &str) -> NodeTargets {
    NodeTargets {
        environment: environment.to_owned(),
        slot_a: NodeTarget {
            address: Ipv4Addr::new(192, 0, 2, 10),
            incarnation: Uuid::from_u128(0xa1),
        },
        slot_b: NodeTarget {
            address: Ipv4Addr::new(192, 0, 2, 11),
            incarnation: Uuid::from_u128(0xb1),
        },
        state_dir: PathBuf::from(state_dir),
    }
}

#[test]
fn the_ssh_channel_needs_a_named_undeployed_environment_and_runs_only_fixed_steps() {
    let new =
        |local, environment| SshNodes::new(local, targets(environment, "/var/lib/op")).map(drop);
    assert_eq!(new(None, "development"), Err("node_environment_unset"));
    assert_eq!(
        new(Some("development"), "production"),
        Err("node_environment_mismatch")
    );
    for deployed in ["staging", "staging-local", "production", "prod", ""] {
        assert_eq!(
            new(Some(deployed), deployed),
            Err("node_adapter_unproven"),
            "{deployed}"
        );
    }
    for state_dir in [
        "var/lib/op",
        "/var/lib/my op",
        "/var/lib/%h",
        "/var/lib/${USER}",
    ] {
        assert_eq!(
            SshNodes::new(Some("test"), targets("test", state_dir)).map(drop),
            Err("node_state_dir_invalid")
        );
    }
    let nodes = SshNodes::new(Some("development"), targets("development", "/var/lib/op"))
        .expect("development");
    let argv = nodes.argv(
        Slot::B,
        NodeStep::Basebackup {
            slot: Slot::B,
            source: Slot::A,
        },
        OPERATION,
    );
    assert_eq!(
        argv,
        [
            "-F",
            "none",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=15",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "UserKnownHostsFile=/var/lib/op/known_hosts/slot_b-00000000-0000-0000-0000-0000000000b1",
            "-o",
            "GlobalKnownHostsFile=/dev/null",
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "IdentityFile=/var/lib/op/operator-node-key",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=4",
            "-o",
            "ClearAllForwardings=yes",
            "-T",
            "root@192.0.2.11",
            "basebackup --slot slot_b --source slot_a \
             --operation 00000000-0000-0000-0000-000000000050",
        ]
    );
}

#[test]
fn the_operator_checks_the_identity_and_pinned_key_before_using_ssh() {
    let scratch = Scratch::new("ssh-pins");
    let nodes = SshNodes::new(
        Some("test"),
        targets("test", scratch.0.to_str().expect("path")),
    )
    .expect("test");
    let key = nodes.identity();
    let pin = nodes.known_hosts(Slot::A);
    let refused = Err(NodeError::Refused("node_identity_unsafe"));
    assert_eq!(nodes.pinned(Slot::A), refused);
    fs::write(&key, "fixture").expect("identity");
    fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).expect("mode");
    assert_eq!(nodes.pinned(Slot::A), refused);
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).expect("mode");
    assert_eq!(
        nodes.pinned(Slot::A),
        Err(NodeError::Refused("node_host_key_unpinned"))
    );
    fs::create_dir_all(pin.parent().expect("parent")).expect("known_hosts");
    fs::write(&pin, "fixture").expect("pin");
    fs::set_permissions(&pin, fs::Permissions::from_mode(0o644)).expect("mode");
    assert_eq!(nodes.pinned(Slot::A), Ok(()));
    fs::set_permissions(&pin, fs::Permissions::from_mode(0o666)).expect("mode");
    assert_eq!(
        nodes.pinned(Slot::A),
        Err(NodeError::Refused("node_host_key_unpinned"))
    );
    fs::remove_file(&pin).expect("remove fixture");
    std::os::unix::fs::symlink(&key, &pin).expect("link");
    assert_eq!(
        nodes.pinned(Slot::A),
        Err(NodeError::Refused("node_host_key_unpinned"))
    );
    assert_eq!(
        nodes.pinned(Slot::B),
        Err(NodeError::Refused("node_host_key_unpinned"))
    );
}

/// A killed local process or a remote temporary failure is no evidence
/// that a fenced node is unreachable.
#[test]
fn the_ssh_exit_says_what_is_known_about_the_node() {
    assert_eq!(answer(Some(0), b"3\n", b""), Ok("3".to_owned()));
    assert_eq!(
        answer(Some(0), b"3\n4\n", b""),
        Err(NodeError::Refused("node_answer_unreadable"))
    );
    assert_eq!(
        answer(
            Some(255),
            b"",
            b"ssh: connect to host 192.0.2.10 port 22: timed out"
        ),
        Err(NodeError::Unreachable("node_unreachable"))
    );
    assert_eq!(
        answer(Some(255), b"", b"Host key verification failed.\r\n"),
        Err(NodeError::Refused("node_host_key_changed"))
    );
    for text in ["Permission denied (publickey).", "bad configuration", ""] {
        assert_eq!(
            answer(Some(255), b"", text.as_bytes()),
            Err(NodeError::Refused("ssh_connection_unproven"))
        );
    }
    assert_eq!(answer(None, b"", b""), Err(NodeError::Retry("ssh_killed")));
    assert_eq!(
        answer(Some(75), b"", b""),
        Err(NodeError::Retry("node_step_retry"))
    );
    assert_eq!(
        answer(Some(65), b"", b""),
        Err(NodeError::Refused("node_step_refused"))
    );
}

fn fence() -> FenceReceipt {
    FenceReceipt {
        operation: FAILOVER,
        fenced_slot: Slot::A,
        fenced_activation: Uuid::from_u128(0x90),
    }
}

fn fenced_provider() -> Operator {
    let mut provider = Operator::new(Log::default());
    *provider.node(Slot::A) = fenced_node(Slot::A, FAILOVER);
    provider
}

#[tokio::test]
async fn an_unreachable_node_counts_as_drained_only_when_it_is_the_fenced_one() {
    let mut provider = fenced_provider();
    let gone = channel(Err(NodeError::Unreachable("node_unreachable")), Ok("0"));
    let mut writers = NodeWriters::new(gone, &mut provider, &fence(), OPERATION, DEADLINES);
    assert_eq!(
        writers.stop_applications(OPERATION).await,
        Err(WritersError::Refused("writer_step_unconfirmed"))
    );
    writers.channel.answers[1] = Ok(r#"{"step":"stop-writers","slot":"slot_b","operation":"00000000-0000-0000-0000-000000000050","done":true}"#.to_owned());
    assert_eq!(writers.stop_applications(OPERATION).await, Ok(()));
    assert_eq!(
        writers.close_pools(OPERATION).await,
        Err(WritersError::Refused("writer_step_unconfirmed"))
    );
    writers.channel.answers[1] = Ok("0".to_owned());
    assert_eq!(writers.writer_sessions().await, Ok(0));
    assert!(
        writers
            .channel()
            .operations
            .iter()
            .all(|operation| *operation == OPERATION),
        "the count names the real operation"
    );
    for (a, b) in [
        (Err(NodeError::Retry("node_step_retry")), Ok("0")),
        (Ok("0"), Err(NodeError::Unreachable("node_unreachable"))),
    ] {
        let mut provider = fenced_provider();
        let mut writers =
            NodeWriters::new(channel(a, b), &mut provider, &fence(), OPERATION, DEADLINES);
        assert!(
            matches!(
                writers.writer_sessions().await,
                Err(WritersError::Unavailable(_))
            ),
            "a retry of the fenced node or an unfenced node gone is never zero"
        );
    }
    let mut provider = fenced_provider();
    let mut counted = NodeWriters::new(
        channel(Ok("2"), Ok("1")),
        &mut provider,
        &fence(),
        OPERATION,
        DEADLINES,
    );
    assert_eq!(counted.writer_sessions().await, Ok(3));
    for invalid in ["two", "+0", "00", "0 ", "4294967296", ""] {
        let mut provider = fenced_provider();
        let mut unreadable = NodeWriters::new(
            channel(Ok(invalid), Ok("0")),
            &mut provider,
            &fence(),
            OPERATION,
            DEADLINES,
        );
        assert_eq!(
            unreadable.writer_sessions().await,
            Err(WritersError::Refused("writer_sessions_unreadable"))
        );
    }
}

#[tokio::test]
async fn the_fence_is_read_back_before_the_sessions_are_counted() {
    let mut provider = fenced_provider();
    provider.node(Slot::A).tang_closed = false;
    let gone = channel(Err(NodeError::Unreachable("node_unreachable")), Ok("0"));
    let mut writers = NodeWriters::new(gone, &mut provider, &fence(), OPERATION, DEADLINES);
    assert_eq!(
        writers.writer_sessions().await,
        Err(WritersError::Refused("fence_lost"))
    );
    assert!(
        writers.channel().asked.is_empty(),
        "no count without the fence"
    );
}

#[tokio::test]
async fn the_rebuild_reads_the_volume_the_node_reports() {
    let volume = r#"{"slot":"slot_a","incarnation":"00000000-0000-0000-0000-000000000011","wiped":true,"basebackup_activation":"00000000-0000-0000-0000-000000000090","basebackup_start_lsn":100663296}"#;
    let done = r#"{"step":"wipe-slot","slot":"slot_a","operation":"00000000-0000-0000-0000-000000000050","done":true}"#;
    let mut rebuild = NodeRebuild {
        channel: channel(Ok(done), Ok("")),
    };
    assert_eq!(rebuild.wipe(Slot::A, OPERATION).await, Ok(()));
    rebuild.channel.answers[0] = Ok(volume.to_owned());
    let rebuilt = rebuild
        .basebackup(Slot::A, Slot::B, OPERATION)
        .await
        .expect("volume");
    assert_eq!((rebuilt.slot, rebuilt.wiped), (Slot::A, true));
    assert_eq!(rebuilt.basebackup_start_lsn, 0x0600_0000);
    assert_eq!(
        rebuild.channel.asked,
        [
            (Slot::A, NodeStep::Wipe(Slot::A)),
            (
                Slot::A,
                NodeStep::Basebackup {
                    slot: Slot::A,
                    source: Slot::B
                }
            )
        ]
    );
    let mut other_slot = NodeRebuild {
        channel: channel(Ok(&volume.replace("slot_a", "slot_b")), Ok("")),
    };
    assert_eq!(
        other_slot.basebackup(Slot::A, Slot::B, OPERATION).await,
        Err(Stopped::Closed("basebackup_answer_unreadable"))
    );
    let mut gone = NodeRebuild {
        channel: channel(Err(NodeError::Unreachable("node_unreachable")), Ok("")),
    };
    assert_eq!(
        gone.wipe(Slot::A, OPERATION).await,
        Err(Stopped::Retry("node_unreachable"))
    );
}

#[tokio::test]
async fn a_wipe_requires_the_expected_receipt_even_on_a_zero_exit() {
    let done = r#"{"step":"wipe-slot","slot":"slot_a","operation":"00000000-0000-0000-0000-000000000050","done":true}"#;
    for answer in [
        String::new(),
        done.replace("slot_a", "slot_b"),
        done.replace("wipe-slot", "open-api"),
        done.replace("0050", "0051"),
        done.replace("true", "false"),
    ] {
        let mut rebuild = NodeRebuild {
            channel: channel(Ok(&answer), Ok("")),
        };
        assert_eq!(
            rebuild.wipe(Slot::A, OPERATION).await,
            Err(Stopped::Closed("wipe_answer_unreadable"))
        );
    }
}

#[tokio::test]
async fn the_drain_rejects_another_operation_before_contacting_either_node() {
    let mut provider = fenced_provider();
    let gone = channel(Err(NodeError::Unreachable("node_unreachable")), Ok("0"));
    let mut writers = NodeWriters::new(gone, &mut provider, &fence(), OPERATION, DEADLINES);
    assert_eq!(
        writers.stop_applications(FAILOVER).await,
        Err(WritersError::Refused("writer_operation_mismatch"))
    );
    assert_eq!(
        writers.close_pools(FAILOVER).await,
        Err(WritersError::Refused("writer_operation_mismatch"))
    );
    assert!(writers.channel().asked.is_empty());
    assert_eq!(writers.writer_sessions().await, Ok(0));
    assert_eq!(writers.channel().operations, [OPERATION, OPERATION]);
}

const STOPPED_A: &str = r#"{"step":"stop-writers","slot":"slot_a","operation":"00000000-0000-0000-0000-000000000050","done":true}"#;

/// The rejoin's stop: one `stop-writers` of the rejoin's operation, on the
/// rejoined slot's node only, never on the other (the live writer's).
#[tokio::test]
async fn the_writer_stop_addresses_only_the_rejoined_slots_node_once() {
    let mut stop = NodeStop {
        channel: channel(Ok(STOPPED_A), Err(NodeError::Refused("never_asked"))),
    };
    assert_eq!(stop.stop_writers(Slot::A, OPERATION).await, Ok(()));
    assert_eq!(
        stop.channel.asked,
        [(Slot::A, NodeStep::StopWriters(Slot::A))]
    );
    assert_eq!(stop.channel.operations, [OPERATION]);

    let stopped_b = STOPPED_A.replace("slot_a", "slot_b");
    let mut stop = NodeStop {
        channel: channel(Err(NodeError::Refused("never_asked")), Ok(&stopped_b)),
    };
    assert_eq!(stop.stop_writers(Slot::B, OPERATION).await, Ok(()));
    assert_eq!(
        stop.channel.asked,
        [(Slot::B, NodeStep::StopWriters(Slot::B))]
    );
}

/// Only the node's own done line for this step, slot and operation is a
/// stop; any other exit-0 answer closes the run after the single call.
#[tokio::test]
async fn the_writer_stop_needs_the_nodes_done_line() {
    for answer in [
        String::new(),
        "0".to_owned(),
        "not json".to_owned(),
        // Another node answered: the channel reached the wrong machine.
        STOPPED_A.replace("slot_a", "slot_b"),
        STOPPED_A.replace("stop-writers", "close-services"),
        STOPPED_A.replace("0050", "0051"),
        STOPPED_A.replace("true", "false"),
        STOPPED_A.replace("}", r#","extra":1}"#),
    ] {
        let mut stop = NodeStop {
            channel: channel(Ok(&answer), Ok(STOPPED_A)),
        };
        assert_eq!(
            stop.stop_writers(Slot::A, OPERATION).await,
            Err(Stopped::Closed("writer_step_unconfirmed")),
            "{answer}"
        );
        assert_eq!(
            stop.channel.asked,
            [(Slot::A, NodeStep::StopWriters(Slot::A))]
        );
    }
}

/// A refusal closes with the node's code; an unreachable or retry-able
/// node is a retry, never a stop, and is not retried here.
#[tokio::test]
async fn the_writer_stop_maps_each_node_error() {
    for (error, expected) in [
        (
            NodeError::Refused("node_step_refused"),
            Stopped::Closed("node_step_refused"),
        ),
        (
            NodeError::Refused("ssh_connection_unproven"),
            Stopped::Closed("ssh_connection_unproven"),
        ),
        (
            NodeError::Retry("node_step_retry"),
            Stopped::Retry("node_step_retry"),
        ),
        (
            NodeError::Retry("node_step_timeout"),
            Stopped::Retry("node_step_timeout"),
        ),
        (
            NodeError::Unreachable("node_unreachable"),
            Stopped::Retry("node_unreachable"),
        ),
    ] {
        let mut stop = NodeStop {
            channel: channel(Err(error), Ok(STOPPED_A)),
        };
        assert_eq!(
            stop.stop_writers(Slot::A, OPERATION).await,
            Err(expected),
            "{error:?}"
        );
        assert_eq!(stop.channel.asked.len(), 1, "{error:?}: exactly one call");
    }
}

/// D4: the drain's stop names each node's own slot, so a node reached at
/// the other's address refuses instead of stopping; the pool check and the
/// count name no slot.
#[tokio::test]
async fn the_drain_names_each_nodes_own_slot() {
    let mut provider = fenced_provider();
    let stopped_b = STOPPED_A.replace("slot_a", "slot_b");
    let mut writers = NodeWriters::new(
        channel(Ok(STOPPED_A), Ok(&stopped_b)),
        &mut provider,
        &fence(),
        OPERATION,
        DEADLINES,
    );
    assert_eq!(writers.stop_applications(OPERATION).await, Ok(()));
    assert_eq!(
        writers.channel().asked,
        [
            (Slot::A, NodeStep::StopWriters(Slot::A)),
            (Slot::B, NodeStep::StopWriters(Slot::B))
        ]
    );
    writers.channel.answers = [Ok("0".to_owned()), Ok("0".to_owned())];
    assert_eq!(writers.writer_sessions().await, Ok(0));
    assert_eq!(
        writers.channel().asked[2..],
        [
            (Slot::A, NodeStep::WriterSessions),
            (Slot::B, NodeStep::WriterSessions)
        ]
    );
}

const ENVIRONMENTS: [&str; 5] = ["test", "development", "production", "staging", ""];

/// Every node step. The `match` has no wildcard arm, so a new step breaks
/// this helper until it is listed here and checked below.
fn every_step() -> [NodeStep; 17] {
    let steps = [
        NodeStep::CloseServices(Slot::A),
        NodeStep::OpenIngest,
        NodeStep::StartSaltRotator,
        NodeStep::OpenApi,
        NodeStep::StopWriters(Slot::A),
        NodeStep::ClosePools,
        NodeStep::WriterSessions,
        NodeStep::Wipe(Slot::A),
        NodeStep::Basebackup {
            slot: Slot::A,
            source: Slot::B,
        },
        NodeStep::RejoinSession(Slot::A),
        NodeStep::RecoverySession(Slot::A),
        NodeStep::RecoveryProbe(Slot::A),
        NodeStep::RecoveryQuiet(Slot::A),
        NodeStep::RecoveryChoice(Slot::A),
        NodeStep::Promote(Slot::A),
        NodeStep::ClusterStatus(Slot::A),
        NodeStep::HostRecord(Slot::A),
    ];
    for step in steps {
        match step {
            NodeStep::CloseServices(_)
            | NodeStep::OpenIngest
            | NodeStep::StartSaltRotator
            | NodeStep::OpenApi
            | NodeStep::StopWriters(_)
            | NodeStep::ClosePools
            | NodeStep::WriterSessions
            | NodeStep::Wipe(_)
            | NodeStep::Basebackup { .. }
            | NodeStep::RejoinSession(_)
            | NodeStep::RecoverySession(_)
            | NodeStep::RecoveryProbe(_)
            | NodeStep::RecoveryQuiet(_)
            | NodeStep::RecoveryChoice(_)
            | NodeStep::Promote(_)
            | NodeStep::ClusterStatus(_)
            | NodeStep::HostRecord(_) => {}
        }
    }
    steps
}

/// A release build (no `test-hooks`) runs `/usr/bin/ssh` with an empty
/// environment for every step, whatever `METRILARK__ENV` says.
#[cfg(not(feature = "test-hooks"))]
#[test]
fn a_release_build_never_looks_ssh_up_on_the_program_path() {
    for step in every_step() {
        for environment in ENVIRONMENTS {
            assert!(
                !inherits_path(environment, step),
                "release build passes PATH: {environment:?} {step:?}"
            );
            assert_eq!(
                ssh_program(environment, step),
                "/usr/bin/ssh",
                "release build runs ssh from PATH: {environment:?} {step:?}"
            );
        }
    }
}

/// In a `test-hooks` build only the recovery steps under an operator
/// `test` environment use the program path; everything else stays
/// absolute with an empty environment.
#[cfg(feature = "test-hooks")]
#[test]
fn only_test_recovery_steps_pass_the_program_path_to_ssh() {
    for step in every_step() {
        let recovery = matches!(
            step,
            NodeStep::RecoverySession(_)
                | NodeStep::RecoveryQuiet(_)
                | NodeStep::RecoveryProbe(_)
                | NodeStep::RecoveryChoice(_)
        );
        for environment in ENVIRONMENTS {
            let on_stand = recovery && environment == "test";
            assert_eq!(
                inherits_path(environment, step),
                on_stand,
                "program path for {environment:?} {step:?}"
            );
            let expected = if on_stand { "ssh" } else { "/usr/bin/ssh" };
            assert_eq!(
                ssh_program(environment, step),
                expected,
                "ssh program for {environment:?} {step:?}"
            );
        }
    }
}
