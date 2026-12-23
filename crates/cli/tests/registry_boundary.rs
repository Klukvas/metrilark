//! `metrilark registry run`: only the worker's collector and ClickHouse logins,
//! static codes, and no configuration value reflected.

use std::process::{Command, Output};

fn cli(args: &[&str], overrides: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(args)
        .envs(overrides.iter().copied())
        .output()
        .expect("run CLI process")
}

const UNREACHABLE: [(&str, &str); 6] = [
    ("METRILARK__COLLECTOR_DB__HOST", "127.0.0.1"),
    ("METRILARK__COLLECTOR_DB__PORT", "1"),
    ("METRILARK__COLLECTOR_DB__PASSWORD", "collector-canary"),
    ("METRILARK__COLLECTOR_DB__ACQUIRE_TIMEOUT_MS", "100"),
    ("METRILARK__CLICKHOUSE_WORKER__URL", "http://127.0.0.1:1"),
    ("METRILARK__CLICKHOUSE_WORKER__PASSWORD", "worker-canary"),
];

#[test]
fn registry_run_rejects_extra_arguments() {
    for args in [
        vec!["registry"],
        vec!["registry", "run", "--now"],
        vec!["registry", "other"],
    ] {
        let result = cli(&args, &UNREACHABLE);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, b"invalid_arguments\n");
    }
}

#[test]
fn registry_run_needs_its_own_logins() {
    let missing_password = cli(
        &["registry", "run"],
        &[
            ("METRILARK__COLLECTOR_DB__HOST", "127.0.0.1"),
            ("METRILARK__CONTROL_DB__PASSWORD", "control-canary"),
        ],
    );
    assert!(!missing_password.status.success());
    assert_eq!(missing_password.stderr, b"collector_credentials_invalid\n");

    let migration_clickhouse = cli(
        &["registry", "run"],
        &[
            ("METRILARK__COLLECTOR_DB__HOST", "127.0.0.1"),
            ("METRILARK__COLLECTOR_DB__PASSWORD", "collector-canary"),
            ("METRILARK__CLICKHOUSE__URL", "http://127.0.0.1:1"),
            ("METRILARK__CLICKHOUSE__PASSWORD", "admin-canary"),
        ],
    );
    assert!(!migration_clickhouse.status.success());
    assert_eq!(
        migration_clickhouse.stderr,
        b"clickhouse_worker_configuration_invalid\n"
    );
}

#[test]
fn registry_run_failure_hides_connection_values() {
    let mut overrides = UNREACHABLE.to_vec();
    overrides.push(("METRILARK__COLLECTOR_DB__USER", "user-canary"));
    let result = cli(&["registry", "run"], &overrides);
    assert!(!result.status.success());
    assert_eq!(result.stderr, b"registry_run_database_failed\n");
    let stdout = String::from_utf8_lossy(&result.stdout);
    for canary in ["collector-canary", "worker-canary", "user-canary"] {
        assert!(!stdout.contains(canary), "{canary} reflected");
    }
}

#[test]
fn registry_reconcile_needs_its_logins_before_any_database() {
    // 4-07 S11: the command exists; without the journal failover login it
    // refuses before a connection, and no collector login is ever read.
    let result = cli(&["registry", "reconcile", "--mode", "pitr"], &UNREACHABLE);
    assert!(!result.status.success());
    assert_eq!(result.stderr, b"journal_failover_credentials_invalid\n");
    assert!(result.stdout.is_empty());
}
