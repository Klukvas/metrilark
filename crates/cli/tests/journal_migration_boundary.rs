//! Journal deployment credentials and diagnostics stay isolated from all runtime pools.
use std::process::{Command, Output};

fn cli(args: &[&str], overrides: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(args)
        .envs(overrides.iter().copied())
        .output()
        .expect("run journal migration CLI")
}

#[test]
fn journal_help_and_arguments_never_load_credentials() {
    let output = cli(
        &["migrate-journal", "--help"],
        &[("METRILARK__JOURNAL_MIGRATION_DB__PORT", "invalid")],
    );
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("METRILARK__JOURNAL_MIGRATION_DB"));
    assert!(output.stderr.is_empty());
    let output = cli(&["migrate-journal", "postgres://private-canary"], &[]);
    assert!(!output.status.success());
    assert_eq!(output.stderr, b"invalid_arguments\n");
    assert!(output.stdout.is_empty());
}

#[test]
fn journal_requires_its_own_explicit_migration_identity() {
    for (overrides, expected) in [
        (
            vec![
                ("METRILARK__MIGRATION_DB__USER", "cp_actor"),
                ("METRILARK__MIGRATION_DB__PASSWORD", "private-canary"),
            ],
            "journal_migration_configuration_invalid\n",
        ),
        (
            vec![("METRILARK__JOURNAL_MIGRATION_DB__USER", "journal_actor")],
            "journal_migration_credentials_invalid\n",
        ),
        (
            vec![("METRILARK__JOURNAL_MIGRATION_DB__PORT", "private-canary")],
            "journal_migration_configuration_invalid\n",
        ),
    ] {
        let output = cli(&["migrate-journal"], &overrides);
        assert!(!output.status.success());
        assert_eq!(output.stderr, expected.as_bytes());
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn journal_connect_failure_hides_values_and_ignores_cp_and_runtime_config() {
    let output = cli(
        &["migrate-journal"],
        &[
            ("METRILARK__JOURNAL_MIGRATION_DB__HOST", "127.0.0.1"),
            ("METRILARK__JOURNAL_MIGRATION_DB__PORT", "1"),
            (
                "METRILARK__JOURNAL_MIGRATION_DB__USER",
                "private-user-canary",
            ),
            ("METRILARK__JOURNAL_MIGRATION_DB__PASSWORD", "123456"),
            ("METRILARK__JOURNAL_MIGRATION_DB__ACQUIRE_TIMEOUT_MS", "100"),
            ("METRILARK__MIGRATION_DB__PORT", "invalid-canary"),
            ("METRILARK__JOURNAL_DB__PORT", "invalid-canary"),
        ],
    );
    assert!(!output.status.success());
    assert_eq!(output.stderr, b"journal_migration_connect_failed\n");
    assert!(output.stdout.is_empty());
}
