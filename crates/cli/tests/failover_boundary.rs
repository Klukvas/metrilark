//! 4-07 S10: `maintenance pause|resume` and `auth revoke-all|expire-tokens`
//! at the process boundary. Exact argv, only `METRILARK__FAILOVER_DB__*`,
//! static codes, nothing reflected.
use std::process::{Command, Output};

fn cli(args: &[&str], overrides: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(args)
        .envs(overrides.iter().copied())
        .output()
        .expect("run CLI process")
}

#[test]
fn malformed_commands_are_usage_errors_before_any_configuration() {
    for args in [
        vec!["auth", "revoke-all", "--user", "private-canary"],
        vec!["auth", "expire-tokens", "private-canary"],
        vec!["auth", "private-canary"],
        vec!["maintenance", "pause"],
        vec!["maintenance", "pause", "all"],
        vec!["maintenance", "pause", "all", "--reason"],
        vec!["maintenance", "pause", "all", "--reason", " "],
        vec!["maintenance", "pause", "--reason", "drill", "all"],
        vec!["maintenance", "pause", "retention", "--reason", "drill"],
        vec![
            "maintenance",
            "pause",
            "private-canary",
            "--reason",
            "drill",
        ],
        vec!["maintenance", "resume"],
        vec!["maintenance", "resume", "reports"],
        vec!["maintenance", "resume", "all", "--reason", "drill"],
        vec!["maintenance", "private-canary"],
    ] {
        let result = cli(&args, &[("METRILARK__FAILOVER_DB__PORT", "not-a-port")]);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, b"invalid_arguments\n", "{args:?}");
    }
}

#[test]
fn commands_read_only_the_failover_login() {
    let operator_only = [
        ("METRILARK__OPERATOR_DB__HOST", "127.0.0.1"),
        (
            "METRILARK__OPERATOR_DB__PASSWORD",
            "operator-password-canary",
        ),
        ("METRILARK__CONTROL_DB__PASSWORD", "control-password-canary"),
    ];
    for args in [
        vec!["auth", "revoke-all"],
        vec!["auth", "expire-tokens"],
        vec!["maintenance", "pause", "all", "--reason", "drill"],
        vec!["maintenance", "resume", "deletion_runner"],
    ] {
        let result = cli(&args, &operator_only);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, b"failover_credentials_invalid\n", "{args:?}");
        let invalid = cli(&args, &[("METRILARK__FAILOVER_DB__PORT", "private-canary")]);
        assert_eq!(
            invalid.stderr, b"failover_configuration_invalid\n",
            "{args:?}"
        );
    }
}

#[test]
fn unreachable_database_fails_with_the_step_code_only() {
    let unreachable = [
        ("METRILARK__FAILOVER_DB__HOST", "127.0.0.1"),
        ("METRILARK__FAILOVER_DB__PORT", "1"),
        ("METRILARK__FAILOVER_DB__USER", "postgres"),
        ("METRILARK__FAILOVER_DB__PASSWORD", "fake-password-canary"),
        ("METRILARK__FAILOVER_DB__ACQUIRE_TIMEOUT_MS", "100"),
    ];
    for (args, code) in [
        (vec!["auth", "revoke-all"], "auth_revoke_all_failed\n"),
        (vec!["auth", "expire-tokens"], "auth_expire_tokens_failed\n"),
        (
            vec!["maintenance", "pause", "all", "--reason", "private-canary"],
            "maintenance_pause_failed\n",
        ),
        (
            vec!["maintenance", "resume", "all"],
            "maintenance_resume_failed\n",
        ),
    ] {
        let result = cli(&args, &unreachable);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty());
        assert_eq!(String::from_utf8_lossy(&result.stderr), code, "{args:?}");
    }
}
