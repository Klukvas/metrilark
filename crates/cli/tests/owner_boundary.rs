//! `metrilark owner assign` at the process boundary, like `auth revoke`:
//! two explicit identifiers, static codes, nothing reflected.
use std::process::{Command, Output};

const ORG: &str = "018f0000-0000-7000-8000-000000000001";
const USER: &str = "018f0000-0000-7000-8000-000000000002";
const NIL: &str = "00000000-0000-0000-0000-000000000000";

fn cli(args: &[&str], overrides: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(args)
        .envs(overrides.iter().copied())
        .output()
        .expect("run CLI process")
}

#[test]
fn assign_requires_two_explicit_uuids_in_order() {
    for args in [
        vec!["owner"],
        vec!["owner", "assign"],
        vec!["owner", "assign", "--organization", ORG],
        vec!["owner", "assign", "--organization", ORG, "--user"],
        vec!["owner", "assign", "--user", USER, "--organization", ORG],
        vec![
            "owner",
            "assign",
            "--organization",
            "private-canary",
            "--user",
            USER,
        ],
        vec![
            "owner",
            "assign",
            "--organization",
            ORG,
            "--user",
            "private-canary",
        ],
        vec!["owner", "assign", "--organization", NIL, "--user", USER],
        vec!["owner", "assign", "--organization", ORG, "--user", NIL],
        vec![
            "owner",
            "assign",
            "--organization",
            ORG,
            "--user",
            USER,
            "--force",
        ],
        vec!["owner", "assign", "--all"],
        vec!["owner", "transfer"],
    ] {
        let result = cli(&args, &[]);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, b"invalid_arguments\n", "{args:?}");
    }
}

#[test]
fn assign_uses_only_the_operator_identity_and_hides_its_dsn() {
    let result = cli(
        &["owner", "assign", "--organization", ORG, "--user", USER],
        &[
            ("METRILARK__MIGRATION_DB__PORT", "private-canary"),
            ("METRILARK__OPERATOR_DB__HOST", "127.0.0.1"),
            ("METRILARK__OPERATOR_DB__PORT", "1"),
            ("METRILARK__OPERATOR_DB__PASSWORD", "fake-password-canary"),
            ("METRILARK__OPERATOR_DB__ACQUIRE_TIMEOUT_MS", "100"),
        ],
    );
    assert!(!result.status.success());
    // The JSON log keeps the cause as a stable code, never the DSN or password.
    let log = String::from_utf8_lossy(&result.stdout);
    assert!(log.contains("\"code\":\"auth_db_pool_timeout\""), "{log}");
    assert!(!log.contains("canary"), "{log}");
    assert_eq!(result.stderr, b"owner_assign_failed\n");
}
