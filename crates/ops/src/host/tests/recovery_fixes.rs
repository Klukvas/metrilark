//! The fixes after the review of the recovery channel: the recovery steps
//! hold the slot against the opening steps and the wipe (item 1), a busy
//! lock is a retry (item 3), only a node whose own root-owned file says
//! `test` runs them at all (item 4), and the node's budget outlasts the
//! actor's (item 7).

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use super::{Fleet, REJOIN, node};
use crate::fencing::fake::{Scratch, writer};
use crate::fencing::node_step::NodeStep;
use crate::host::recovery_hold::RecoveryHold;
use crate::host::{COMPOSE_MARGIN, HostError, Node, recovery, run_step};
use crate::restore::core::host_record::Slot;
use metrilark_ingestion::budget_sampler::seed::sink_actor::SESSION_LIMIT;

const RECOVERY_STEPS: [NodeStep; 3] = [
    NodeStep::RecoverySession(Slot::A),
    NodeStep::RecoveryProbe(Slot::A),
    NodeStep::RecoveryQuiet(Slot::A),
];

const OPENING_STEPS: [NodeStep; 3] = [
    NodeStep::OpenIngest,
    NodeStep::StartSaltRotator,
    NodeStep::OpenApi,
];

/// Root's `node-environment` next to the scratch profiles file.
fn say_environment(scratch: &Scratch, text: &str, mode: u32) {
    let path = scratch.0.join("node-environment");
    fs::write(&path, text).expect("environment");
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("mode");
}

fn test_node(name: &str) -> (Scratch, Node) {
    let scratch = Scratch::new(name);
    let node = node(&scratch, "journal-a\n").expect("node");
    say_environment(&scratch, "test\n", 0o644);
    (scratch, node)
}

/// Refused before the runtime starts, so before stdin is read and before
/// the recovery registration is opened: whatever the registration says,
/// it is never consulted on a node that does not call itself a test node.
#[test]
fn recovery_steps_refuse_before_stdin_unless_the_node_says_test() {
    let scratch = Scratch::new("recovery-environment");
    let node = node(&scratch, "journal-a\n").expect("node");
    let refused = Err(HostError::Refused("node_environment_not_test"));
    let cases: [Option<(&str, u32)>; 5] = [
        None,
        Some(("staging\n", 0o644)),
        Some(("production\n", 0o644)),
        Some(("test\nproduction\n", 0o644)),
        // Anyone in the group could make it say test.
        Some(("test\n", 0o664)),
    ];
    for case in cases {
        if let Some((text, mode)) = case {
            say_environment(&scratch, text, mode);
        }
        for step in RECOVERY_STEPS {
            let mut fleet = Fleet::default();
            assert_eq!(
                run_step(&node, &mut fleet, step, REJOIN),
                refused,
                "{case:?} {step:?}"
            );
            assert!(fleet.started.is_empty() && fleet.stopped.is_empty());
        }
    }
    say_environment(&scratch, "test\n", 0o644);
    assert_eq!(node.require_test_environment(), Ok(()));
}

/// While a recovery step holds the slot, ingest, the API and the salt
/// rotator stay closed even for the promoting operation; they open as
/// soon as it ends.
#[test]
fn opening_steps_wait_for_a_running_recovery_step() {
    let (_scratch, node) = test_node("recovery-open");
    let active = writer(Slot::A, 12);
    let operation = active.operation.expect("promotion");
    node.store()
        .lock()
        .expect("lock")
        .replace(&active)
        .expect("record");
    let hold = RecoveryHold::take(&node).expect("recovery hold");
    let mut fleet = Fleet::default();
    for step in OPENING_STEPS {
        assert_eq!(
            run_step(&node, &mut fleet, step, operation),
            Err(HostError::Retry("slot_change_busy")),
            "{step:?}"
        );
    }
    assert!(fleet.started.is_empty());
    drop(hold);
    for step in OPENING_STEPS {
        run_step(&node, &mut fleet, step, operation).expect("open");
    }
    assert_eq!(fleet.started.len(), OPENING_STEPS.len());
}

/// A recovery step that meets a slot change or a rejoin session holding
/// `host.lock` is told to retry, before it reads its request.
#[test]
fn a_recovery_step_meeting_a_busy_slot_is_a_retry() {
    let (_scratch, node) = test_node("recovery-busy");
    let change = node.changing_slot().expect("a wipe in flight");
    for step in RECOVERY_STEPS {
        assert_eq!(
            run_step(&node, &mut Fleet::default(), step, REJOIN),
            Err(HostError::Retry("slot_change_busy")),
            "{step:?}"
        );
    }
    drop(change);
    let rejoin = node.store().lock().expect("a rejoin session");
    for step in RECOVERY_STEPS {
        assert_eq!(
            run_step(&node, &mut Fleet::default(), step, REJOIN),
            Err(HostError::Retry("host_record_busy")),
            "{step:?}"
        );
    }
    drop(rejoin);
    // The refused attempts released what they had taken.
    drop(RecoveryHold::take(&node).expect("free again"));
}

/// The node stops a recovery session only after the request read and the
/// actor's own limit have both run out (item 7).
#[test]
fn the_node_budget_outlasts_the_request_and_the_actor() {
    let budget = NodeStep::RecoverySession(Slot::A)
        .deadline()
        .saturating_sub(COMPOSE_MARGIN);
    assert!(
        budget > recovery::REQUEST_LIMIT + SESSION_LIMIT,
        "{budget:?}"
    );
}
