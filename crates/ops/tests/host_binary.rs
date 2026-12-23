//! The `metrilark-host` process boundary (4-08 S19d): what the forced
//! command does with lines that are not steps, and that every refusal is
//! one of its own exit codes, never ssh's 255. Runs the built binary on
//! this machine, which is no node: a valid step is refused for want of the
//! node's slot file before anything else is read.

use std::process::{Command, Output};

use metrilark_ops::fencing::node_step::exit;

const OPERATION: &str = "01234567-89ab-cdef-0123-456789abcdef";

fn host(arguments: &[&str], ssh_command: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_metrilark-host"));
    command.args(arguments).env_remove("SSH_ORIGINAL_COMMAND");
    if let Some(line) = ssh_command {
        command.env("SSH_ORIGINAL_COMMAND", line);
    }
    command.output().expect("metrilark-host runs")
}

fn refusal_code(output: &Output) -> String {
    let line = String::from_utf8(output.stderr.clone()).expect("utf-8 stderr");
    let event: serde_json::Value = serde_json::from_str(line.trim_end()).expect("one json line");
    assert_eq!(event["event"], "node_step_refused");
    event["code"].as_str().expect("code").to_owned()
}

#[test]
fn a_line_that_is_not_a_step_is_a_usage_refusal() {
    let wipe = format!("wipe-slot --slot slot_a --operation {OPERATION}");
    for (arguments, ssh_command) in [
        (vec!["--ssh"], None),
        (vec!["--ssh"], Some("/bin/sh -c id")),
        (vec!["--ssh"], Some(format!("{wipe};reboot").as_str())),
        (vec!["--ssh"], Some(format!("{wipe} --force").as_str())),
        (
            vec!["--ssh"],
            Some(
                format!("recovery-session --slot slot_a --operation {OPERATION} --path extra")
                    .as_str(),
            ),
        ),
        (vec!["--ssh", "extra"], Some(wipe.as_str())),
        (vec![], None),
    ] {
        let output = host(&arguments, ssh_command);
        assert_eq!(
            output.status.code(),
            Some(exit::USAGE),
            "{arguments:?} {ssh_command:?}"
        );
        assert!(output.stdout.is_empty(), "a refusal prints no answer");
        refusal_code(&output);
    }
}

#[test]
fn a_step_off_a_node_is_refused_not_retried() {
    let wipe = format!("wipe-slot --slot slot_a --operation {OPERATION}");
    let output = host(&["--ssh"], Some(&wipe));
    assert_eq!(output.status.code(), Some(exit::REFUSED));
    assert_ne!(output.status.code(), Some(exit::SSH));
    assert_eq!(refusal_code(&output), "node_slot_unknown");
    let recover = format!("recovery-session --slot slot_a --operation {OPERATION}");
    let output = host(&["--ssh"], Some(&recover));
    assert_eq!(output.status.code(), Some(exit::REFUSED));
    assert!(output.stdout.is_empty());
    assert_eq!(refusal_code(&output), "node_slot_unknown");
}

/// The steps of 4-08 P3a: off a node each is refused for want of the
/// node's slot file, before anything else; the slotless `stop-writers` and
/// `close-services` of an operator before D4 are usage refusals.
#[test]
fn the_new_steps_are_refused_off_a_node_and_the_old_stop_lines_are_usage() {
    for step in [
        "promote",
        "cluster-status",
        "host-record",
        "stop-writers",
        "close-services",
    ] {
        let line = format!("{step} --slot slot_b --operation {OPERATION}");
        let output = host(&["--ssh"], Some(&line));
        assert_eq!(output.status.code(), Some(exit::REFUSED), "{line}");
        assert!(output.stdout.is_empty());
        assert_eq!(refusal_code(&output), "node_slot_unknown", "{line}");
    }
    for step in ["stop-writers", "close-services"] {
        let line = format!("{step} --operation {OPERATION}");
        let output = host(&["--ssh"], Some(&line));
        assert_eq!(output.status.code(), Some(exit::USAGE), "{line}");
        assert_eq!(refusal_code(&output), "step_slot_missing", "{line}");
    }
}
