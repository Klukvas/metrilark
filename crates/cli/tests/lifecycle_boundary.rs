//! `metrilark lifecycle cancel` and `metrilark deletion run --now` at the
//! process boundary (4-06 S15): explicit identifiers, a written reason or
//! request reference, static codes, nothing reflected.
use std::process::{Command, Output};

const JOB: &str = "018f0000-0000-7000-8000-000000000001";
const NIL: &str = "00000000-0000-0000-0000-000000000000";

fn cli(args: &[&str], overrides: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(args)
        .envs(overrides.iter().copied())
        .output()
        .expect("run CLI process")
}

fn refused(args: &[&str]) {
    let result = cli(args, &[]);
    assert!(!result.status.success(), "{args:?}");
    assert!(result.stdout.is_empty(), "{args:?}");
    assert_eq!(result.stderr, b"invalid_arguments\n", "{args:?}");
}

#[test]
fn deletion_run_requires_request_ref() {
    let run = ["deletion", "run", "--now", "--skip-grace"];
    for tail in [
        vec!["--project", JOB],
        vec!["--project", JOB, "--request-ref"],
        vec!["--project", JOB, "--request-ref", ""],
        vec!["--project", JOB, "--request-ref", "   "],
        vec!["--request-ref", "REQ-1", "--project", JOB],
        vec!["--project", "private-canary", "--request-ref", "REQ-1"],
        vec!["--project", NIL, "--request-ref", "REQ-1"],
        vec!["--user", JOB, "--request-ref", "REQ-1"],
        vec!["--organization", JOB, "--request-ref", "REQ-1", "--force"],
    ] {
        refused(&[&run[..], &tail[..]].concat());
    }
    // Both flags say the operator means it: no window is skipped by default.
    refused(&[
        "deletion",
        "run",
        "--now",
        "--project",
        JOB,
        "--request-ref",
        "REQ-1",
    ]);
    refused(&[
        "deletion",
        "run",
        "--skip-grace",
        "--project",
        JOB,
        "--request-ref",
        "REQ-1",
    ]);
    refused(&["deletion", "run"]);
}

#[test]
fn lifecycle_cancel_requires_job_and_reason() {
    for args in [
        vec!["lifecycle", "cancel"],
        vec!["lifecycle", "cancel", "--job", JOB],
        vec!["lifecycle", "cancel", "--job", JOB, "--reason", ""],
        vec!["lifecycle", "cancel", "--job", JOB, "--reason", " "],
        vec![
            "lifecycle",
            "cancel",
            "--job",
            NIL,
            "--reason",
            "owner asked",
        ],
        vec![
            "lifecycle",
            "cancel",
            "--job",
            "private-canary",
            "--reason",
            "x",
        ],
        vec!["lifecycle", "cancel", "--reason", "x", "--job", JOB],
        vec!["lifecycle", "resume", "--job", JOB],
    ] {
        refused(&args);
    }
}

#[test]
fn deletion_run_uses_only_the_operator_identity_and_hides_its_dsn() {
    let result = cli(
        &[
            "deletion",
            "run",
            "--now",
            "--skip-grace",
            "--organization",
            JOB,
            "--request-ref",
            "REQ-2026-17",
        ],
        &[
            ("METRILARK__MIGRATION_DB__PORT", "private-canary"),
            ("METRILARK__OPERATOR_DB__HOST", "127.0.0.1"),
            ("METRILARK__OPERATOR_DB__PORT", "1"),
            ("METRILARK__OPERATOR_DB__PASSWORD", "fake-password-canary"),
            ("METRILARK__OPERATOR_DB__ACQUIRE_TIMEOUT_MS", "100"),
        ],
    );
    assert!(!result.status.success());
    let log = String::from_utf8_lossy(&result.stdout);
    assert!(!log.contains("canary"), "{log}");
    assert_eq!(result.stderr, b"deletion_run_failed\n");
}

#[test]
fn lifecycle_cancel_without_a_copy_touches_nothing() {
    let result = cli(
        &[
            "lifecycle",
            "cancel",
            "--job",
            JOB,
            "--reason",
            "owner asked",
        ],
        &[
            ("METRILARK__OPERATOR_DB__HOST", "127.0.0.1"),
            ("METRILARK__OPERATOR_DB__PORT", "1"),
            ("METRILARK__OPERATOR_DB__PASSWORD", "fake-password-canary"),
            ("METRILARK__OPERATOR_DB__ACQUIRE_TIMEOUT_MS", "100"),
        ],
    );
    assert!(!result.status.success());
    assert!(!String::from_utf8_lossy(&result.stdout).contains("canary"));
    assert_eq!(result.stderr, b"lifecycle_copy_configuration_invalid\n");
}
