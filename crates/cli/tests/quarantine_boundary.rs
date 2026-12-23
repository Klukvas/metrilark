use std::process::Command;

#[test]
fn quarantine_reprocess_rejects_bad_argv() {
    for args in [
        vec!["quarantine"],
        vec!["quarantine", "reprocess", "--batch-size"],
        vec!["quarantine", "reprocess", "--batch-size", "0"],
        vec!["quarantine", "reprocess", "--batch-size", "nope"],
        vec!["quarantine", "reprocess", "--unknown"],
        vec!["quarantine", "other"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_metrilark"))
            .env_clear()
            .args(args)
            .output()
            .expect("CLI");
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&result.stderr).contains("private-canary"));
    }
}

#[test]
fn quarantine_reprocess_ignores_migration_identity_and_hides_secrets() {
    let result = Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(["quarantine", "reprocess"])
        .env("METRILARK__MIGRATION_DB__PORT", "private-canary")
        .env("METRILARK__CLICKHOUSE__PASSWORD", "ch-canary-secret")
        .env("METRILARK__OPERATOR_DB__HOST", "127.0.0.1")
        .env("METRILARK__OPERATOR_DB__PORT", "1")
        .env("METRILARK__OPERATOR_DB__PASSWORD", "fake-operator-canary")
        .env("METRILARK__OPERATOR_DB__ACQUIRE_TIMEOUT_MS", "100")
        .env("METRILARK__CLICKHOUSE_REPROCESS__URL", "http://127.0.0.1:1")
        .env(
            "METRILARK__CLICKHOUSE_REPROCESS__PASSWORD",
            "fake-reprocess-canary",
        )
        .output()
        .expect("CLI");
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("maintenance_pause_required")
            || stderr.contains("quarantine_reprocess_failed")
            || stderr.contains("operator_credentials_invalid")
            || stderr.contains("clickhouse_reprocess_credentials_invalid")
            || stderr.contains("operator_configuration_invalid"),
        "stderr={stderr}"
    );
    assert!(!stderr.contains("private-canary"));
    assert!(!stderr.contains("ch-canary-secret"));
    assert!(!stderr.contains("fake-operator-canary"));
    assert!(!stderr.contains("fake-reprocess-canary"));
}

#[test]
fn quarantine_reprocess_rejects_dev_and_control_fallbacks() {
    // Release path: only OPERATOR_DB + CLICKHOUSE_REPROCESS — DEV/CONTROL ignored.
    let result = Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(["quarantine", "reprocess"])
        .env(
            "METRILARK_DEV_CLICKHOUSE_REPROCESS_PASSWORD",
            "dev-reprocess-canary",
        )
        .env("METRILARK__CLICKHOUSE__URL", "http://127.0.0.1:8123")
        .env("METRILARK__CLICKHOUSE__PASSWORD", "ch-app-canary")
        .env("METRILARK__CLICKHOUSE__DATABASE", "metrilark")
        .env("METRILARK__CONTROL_DB__HOST", "127.0.0.1")
        .env("METRILARK__CONTROL_DB__PORT", "5432")
        .env("METRILARK__CONTROL_DB__PASSWORD", "control-canary")
        .output()
        .expect("CLI");
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("operator_configuration_invalid")
            || stderr.contains("operator_credentials_invalid")
            || stderr.contains("clickhouse_reprocess_configuration_invalid")
            || stderr.contains("clickhouse_reprocess_credentials_invalid"),
        "stderr={stderr}"
    );
    assert!(!stderr.contains("dev-reprocess-canary"));
    assert!(!stderr.contains("control-canary"));
    assert!(!stderr.contains("ch-app-canary"));
}
