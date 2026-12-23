use std::process::Command;
#[test]
fn revoke_requires_one_explicit_uuid_and_rejects_bulk_commands() {
    for args in [
        vec!["auth", "revoke"],
        vec!["auth", "revoke", "--user"],
        vec!["auth", "revoke", "--user", "private-canary"],
        vec![
            "auth",
            "revoke",
            "--user",
            "00000000-0000-0000-0000-000000000000",
        ],
        vec!["auth", "revoke", "--all"],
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
fn revoke_ignores_migration_identity_and_hides_operator_dsn() {
    let result = Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args([
            "auth",
            "revoke",
            "--user",
            "018f0000-0000-7000-8000-000000000001",
        ])
        .env("METRILARK__MIGRATION_DB__PORT", "private-canary")
        .env("METRILARK__OPERATOR_DB__HOST", "127.0.0.1")
        .env("METRILARK__OPERATOR_DB__PORT", "1")
        .env("METRILARK__OPERATOR_DB__PASSWORD", "fake-password-canary")
        .env("METRILARK__OPERATOR_DB__ACQUIRE_TIMEOUT_MS", "100")
        .output()
        .expect("CLI");
    assert!(!result.status.success());
    assert_eq!(result.stderr, b"auth_revoke_failed\n");
}
