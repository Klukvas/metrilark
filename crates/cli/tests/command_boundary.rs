//! Exercise the real process boundary: configuration and argv must never be reflected.

use std::io::Write;
use std::process::{Command, Output, Stdio};

fn cli(args: &[&str], overrides: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(args)
        .envs(overrides.iter().copied())
        .output()
        .expect("run CLI process")
}

#[test]
fn direct_recovery_refuses_an_ordinary_parent_before_any_database_access() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("address").port().to_string();
    let env = [
        ("METRILARK__ENV", "test"),
        ("METRILARK__LEDGER_DB__HOST", "127.0.0.1"),
        ("METRILARK__LEDGER_DB__PORT", port.as_str()),
        ("METRILARK__LEDGER_DB__DATABASE", "fixture"),
        ("METRILARK__LEDGER_DB__PASSWORD", "must_never_appear"),
        ("METRILARK__JOURNAL_SAMPLER_DB__HOST", "127.0.0.1"),
        ("METRILARK__JOURNAL_SAMPLER_DB__PORT", port.as_str()),
        (
            "METRILARK__JOURNAL_SAMPLER_DB__PASSWORD_FILE",
            "/unreadable",
        ),
    ];
    for mode in [
        "worker-seal",
        "worker-actuals",
        "worker-hours",
        "journal-hold",
        "journal-confirm",
        "journal-hours",
    ] {
        let out = cli(&["recovery-service", mode], &env);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert_eq!(out.stderr, b"recovery_service_refused\n");
    }
    let actor = cli(&["recovery-actor"], &[("METRILARK__ENV", "test")]);
    assert_eq!(actor.status.code(), Some(1));
    assert!(actor.stdout.is_empty());
    assert_eq!(actor.stderr, b"recovery_service_refused\n");
    for args in [
        &["recovery-service", "unknown"][..],
        &["recovery-service", "worker-seal", "--user", "cp_restore"],
        &["recovery-actor", "--config", "arbitrary"],
    ] {
        let out = cli(args, &env);
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert_eq!(out.stderr, b"invalid_arguments\n");
    }
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}

#[test]
fn help_does_not_load_any_connection_or_secret() {
    let result = cli(
        &["--help"],
        &[
            ("METRILARK__MIGRATION_DB__PORT", "not-a-port"),
            ("METRILARK__JOURNAL_DB__PASSWORD_FILE", "/unreadable"),
            ("RUST_LOG", "invalid-filter"),
        ],
    );
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("forward only"));
    assert!(result.stderr.is_empty());
}

/// 4-08 S18 review: with every login configured, `failover run` refuses on
/// its unwired host adapter before it opens a connection to any base or the
/// copy. One listener stands in for all three: it must see no one.
#[test]
fn failover_run_refuses_unwired_adapters_before_any_connection() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("address").port().to_string();
    let endpoint = format!("http://127.0.0.1:{port}");
    let result = cli(
        &[
            "failover",
            "run",
            "--operation",
            "00000000-0000-0000-0000-000000000007",
            "--started-at",
            "2026-12-18T00:00:00Z",
            "--reason",
            "drill",
        ],
        &[
            ("METRILARK__FAILOVER_DB__HOST", "127.0.0.1"),
            ("METRILARK__FAILOVER_DB__PORT", &port),
            ("METRILARK__FAILOVER_DB__PASSWORD", "private-canary"),
            ("METRILARK__JOURNAL_FAILOVER_DB__HOST", "127.0.0.1"),
            ("METRILARK__JOURNAL_FAILOVER_DB__PORT", &port),
            ("METRILARK__JOURNAL_FAILOVER_DB__PASSWORD", "private-canary"),
            ("METRILARK__LIFECYCLE_COPY__ENDPOINT", &endpoint),
            ("METRILARK__LIFECYCLE_COPY__BUCKET", "lifecycle"),
            ("METRILARK__LIFECYCLE_COPY__REGION", "garage"),
            ("METRILARK__ENV", "development"),
            (
                "METRILARK__LIFECYCLE_COPY__ACCESS_KEY_ID__VALUE",
                "private-canary",
            ),
            (
                "METRILARK__LIFECYCLE_COPY__SECRET_ACCESS_KEY__VALUE",
                "private-canary",
            ),
        ],
    );
    assert!(!result.status.success());
    assert_eq!(result.stderr, b"failover_hosts_adapter_missing\n");
    assert_eq!(result.stdout, b"failover stopped: step=pre\n");
    match listener.accept() {
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock),
        Ok((_, peer)) => panic!("failover run connected from {peer}"),
    }
}

#[test]
fn future_commands_and_unknown_arguments_fail_without_reflection() {
    // 4-08 S18: `failover run` reads its logins only after a valid argv; a
    // well-formed run without configuration stops on the first login.
    let operation = "00000000-0000-0000-0000-000000000007";
    let run = [
        "failover",
        "run",
        "--operation",
        operation,
        "--started-at",
        "2026-12-18T00:00:00Z",
        "--reason",
        "drill",
    ];
    let result = cli(&run, &[]);
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert_eq!(result.stderr, b"failover_credentials_invalid\n");
    // 4-06 S15, 4-07 S10, S11, S21 and 4-08 S18: these commands exist now; a
    // bare word is a usage error.
    for args in [
        vec!["failover"],
        vec!["failover", "run"],
        vec![
            "failover",
            "run",
            "--operation",
            "00000000-0000-0000-0000-000000000000",
            "--started-at",
            "2026-12-18T00:00:00Z",
            "--reason",
            "drill",
        ],
        vec![
            "failover",
            "run",
            "--operation",
            operation,
            "--started-at",
            "yesterday",
            "--reason",
            "drill",
        ],
        vec![
            "failover",
            "run",
            "--operation",
            operation,
            "--started-at",
            "2026-12-18T00:00:00Z",
            "--reason",
            " ",
        ],
        [
            run.as_slice(),
            &["--accept-degradation-loss", "--accept-degradation-loss"],
        ]
        .concat(),
        [run.as_slice(), &["--reason", "again"]].concat(),
        [run.as_slice(), &["--force"]].concat(),
        vec!["ch", "restore"],
        vec![
            "ch", "restore", "gaps", "--from", "x", "--to", "y", "--reason", "other",
        ],
        vec!["deletion"],
        vec!["lifecycle"],
        vec!["auth"],
        vec!["maintenance"],
        vec!["registry", "reconcile"],
        vec!["restore"],
        vec!["restore", "run", "--step", "7"],
        vec!["restore", "run", "--step", "1"],
        vec![
            "restore",
            "run",
            "--step",
            "11a",
            "--mode",
            "replica",
            "--started-at",
            "2026-12-17T00:00:00Z",
        ],
        vec!["restore", "billing-reconcile", "--since", "yesterday"],
        // 4-07 S23b: steps 12-14 check their arguments before any login loads.
        vec!["restore", "run", "--step", "12"],
        vec!["restore", "run", "--step", "12", "--ch", "ch-1"],
        vec![
            "restore",
            "run",
            "--step",
            "12",
            "--ch",
            "../ch-1",
            "--started-at",
            "2026-12-17T00:00:00Z",
        ],
        vec![
            "restore",
            "run",
            "--step",
            "12",
            "--ch",
            "ch-1",
            "--started-at",
            "yesterday",
        ],
        vec![
            "restore",
            "run",
            "--step",
            "12",
            "--ch",
            "ch-1",
            "--started-at",
            "2026-12-17T00:00:00Z",
            "--phase",
            "replay",
        ],
        vec![
            "restore",
            "run",
            "--step",
            "12",
            "--ch",
            "ch-1",
            "--started-at",
            "2026-12-17T00:00:00Z",
            "--load-target",
            "ch-new",
        ],
        vec![
            "restore",
            "run",
            "--step",
            "12",
            "--ch",
            "ch-1",
            "--started-at",
            "2026-12-17T00:00:00Z",
            "--pg",
            "pg-1",
        ],
        vec![
            "restore",
            "run",
            "--step",
            "13",
            "--started-at",
            "2026-12-17T00:00:00Z",
        ],
        vec!["restore", "run", "--step", "14"],
        vec![
            "restore",
            "run",
            "--step",
            "14",
            "--from",
            "2026-12-16T00:00:00Z",
            "--to",
            "2026-12-17T00:00:00Z",
            "--reason",
            "other",
        ],
        vec![
            "restore",
            "run",
            "--step",
            "14",
            "--from",
            "2026-12-17T00:00:00Z",
            "--to",
            "2026-12-16T00:00:00Z",
            "--reason",
            "journal_new_epoch",
        ],
        vec![
            "restore",
            "run",
            "--step",
            "14",
            "--from",
            "yesterday",
            "--to",
            "2026-12-17T00:00:00Z",
            "--reason",
            "journal_new_epoch",
        ],
        // 4-07 S23a: verify needs its start and takes only well-formed copy ids.
        vec!["restore", "verify"],
        vec!["restore", "verify", "--started-at", "yesterday"],
        vec![
            "restore",
            "verify",
            "--started-at",
            "2026-12-17T00:00:00Z",
            "--pg",
            "../pg-1",
        ],
        vec![
            "restore",
            "verify",
            "--started-at",
            "2026-12-17T00:00:00Z",
            "--journal",
            "j-1",
        ],
        vec![
            "restore",
            "verify",
            "--started-at",
            "2026-12-17T00:00:00Z",
            "--ch",
        ],
        vec!["registry", "reconcile", "--mode", "replica"],
        vec![
            "registry",
            "reconcile",
            "--mode",
            "pitr",
            "--confirm",
            "--confirm",
        ],
        vec!["registry", "orphan", "--project", "x"],
    ] {
        let result = cli(&args, &[]);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, b"invalid_arguments\n");
    }
    let result = cli(&["migrate", "postgres://canary:private@localhost/db"], &[]);
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert_eq!(result.stderr, b"invalid_arguments\n");
}

#[test]
fn invalid_configuration_and_diagnostics_emit_only_static_codes() {
    for (overrides, code) in [
        (
            vec![("METRILARK__MIGRATION_DB__PORT", "private-canary")],
            "migration_configuration_invalid\n",
        ),
        (
            vec![("METRILARK__MIGRATION_DB__USER", "migration_actor")],
            "migration_credentials_invalid\n",
        ),
        (
            vec![("RUST_LOG", "private-canary")],
            "telemetry_initialization_failed\n",
        ),
    ] {
        let result = cli(&["migrate"], &overrides);
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, code.as_bytes());
    }
    let ch = cli(
        &["migrate-clickhouse"],
        &[("METRILARK__CLICKHOUSE__PASSWORD", "")],
    );
    assert!(!ch.status.success());
    assert!(ch.stdout.is_empty());
    assert_eq!(ch.stderr, b"clickhouse_migration_credentials_invalid\n");
}

#[test]
fn database_failure_hides_connection_values_and_ignores_other_databases() {
    let result = cli(
        &["migrate"],
        &[
            ("METRILARK__MIGRATION_DB__HOST", "127.0.0.1"),
            ("METRILARK__MIGRATION_DB__PORT", "1"),
            ("METRILARK__MIGRATION_DB__USER", "private-user-canary"),
            (
                "METRILARK__MIGRATION_DB__PASSWORD",
                "private-password-canary",
            ),
            ("METRILARK__MIGRATION_DB__ACQUIRE_TIMEOUT_MS", "100"),
            ("METRILARK__JOURNAL_DB__PORT", "invalid-canary"),
            ("METRILARK__CLICKHOUSE__URL", "private-canary"),
        ],
    );
    assert!(!result.status.success());
    assert_eq!(result.stderr, b"control_plane_migration_connect_failed\n");
    let stdout = String::from_utf8(result.stdout).expect("UTF-8");
    assert_eq!(stdout.lines().count(), 1);
    assert!(stdout.contains("control_plane_migration_connect_failed"));
    assert!(!stdout.contains("private-"));
}

/// The one-shot containers of the deploy and of the operator runbook pass the
/// password on stdin: a pipe answers only the first read, so the command must
/// reach the database after one.
#[test]
fn a_password_piped_as_a_file_is_read_once() {
    // Port 1: nothing listens, so a command that got its password fails on the connection.
    let postgres = |section: &str| {
        [
            ("HOST", "127.0.0.1"),
            ("PORT", "1"),
            ("USER", "postgres"),
            ("ACQUIRE_TIMEOUT_MS", "100"),
        ]
        .map(|(key, value)| (format!("{section}__{key}"), value))
        .to_vec()
    };
    for (command, section, target, code) in [
        (
            &["migrate"][..],
            "METRILARK__MIGRATION_DB",
            postgres("METRILARK__MIGRATION_DB"),
            "control_plane_migration_connect_failed",
        ),
        (
            &["migrate-journal"],
            "METRILARK__JOURNAL_MIGRATION_DB",
            postgres("METRILARK__JOURNAL_MIGRATION_DB"),
            "journal_migration_connect_failed",
        ),
        (
            &["migrate-clickhouse"],
            "METRILARK__CLICKHOUSE",
            vec![(
                "METRILARK__CLICKHOUSE__URL".to_owned(),
                "http://127.0.0.1:1",
            )],
            "clickhouse_migration_execute_failed",
        ),
        (
            &[
                "org",
                "set-plan",
                "--org",
                "0190f1e2-7c4d-7a00-8000-000000000001",
                "--plan",
                "internal",
                "--reason",
                "own organization",
            ],
            "METRILARK__OPERATOR_DB",
            postgres("METRILARK__OPERATOR_DB"),
            "org_set_plan_failed",
        ),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_metrilark"))
            .env_clear()
            .args(command)
            .envs(target)
            .env(format!("{section}__PASSWORD_FILE"), "/dev/stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run CLI process");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(b"private-password-canary\n")
            .expect("write the password");
        let result = child.wait_with_output().expect("CLI output");
        assert!(!result.status.success(), "{command:?}");
        assert_eq!(result.stderr, format!("{code}\n").as_bytes(), "{command:?}");
        let stdout = String::from_utf8(result.stdout).expect("UTF-8");
        assert!(!stdout.contains("private-"), "{command:?}");
    }
}

/// `email unsuppress` reads its address from the same stdin, so the operator
/// password cannot come from there too: one stream carrying both is refused as
/// an address, before anything is read as a password, and nothing is echoed.
#[test]
fn one_stdin_cannot_carry_both_the_address_and_the_password() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(["email", "unsuppress"])
        .env("METRILARK__OPERATOR_DB__PASSWORD_FILE", "/dev/stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run CLI process");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"private-address@example.test\nprivate-password-canary\n")
        .expect("write both");
    let result = child.wait_with_output().expect("CLI output");
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert_eq!(result.stderr, b"invalid_address\n");
}

#[test]
fn clickhouse_target_newer_than_the_binary_stops_before_connecting() {
    let result = cli(
        &["migrate-clickhouse", "--to", "999"],
        &[
            ("METRILARK__CLICKHOUSE__URL", "http://127.0.0.1:1"),
            ("METRILARK__CLICKHOUSE__PASSWORD", "private-password-canary"),
        ],
    );
    assert!(!result.status.success());
    assert_eq!(result.stderr, b"clickhouse_migration_target_ahead\n");
    let stdout = String::from_utf8(result.stdout).expect("UTF-8");
    assert!(!stdout.contains("private-"));
    assert!(!stdout.contains("connect"));
    for args in [
        vec!["migrate-clickhouse", "--to"],
        vec!["migrate-clickhouse", "--to", "three"],
        vec!["migrate-clickhouse", "--to", "+3"],
        vec!["migrate-clickhouse", "--to", "-3"],
        vec!["migrate-clickhouse", "--to", "3", "--to", "4"],
        vec!["migrate-clickhouse", "3"],
    ] {
        let result = cli(&args, &[]);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty(), "{args:?}");
        assert_eq!(result.stderr, b"invalid_arguments\n", "{args:?}");
    }
}

/// 4-08 S12: `ingest pause|resume` checks its arguments and the closed reason
/// before reading any configuration, and never echoes them.
#[test]
fn ingest_pause_refuses_bad_arguments_before_configuration() {
    let environment = "0190f1e2-7c4d-7a00-8000-000000000001";
    for args in [
        vec!["ingest"],
        vec!["ingest", "pause"],
        vec!["ingest", "pause", "--env", environment],
        vec![
            "ingest",
            "pause",
            "--env",
            "private-canary",
            "--reason",
            "abuse",
        ],
        vec![
            "ingest",
            "pause",
            "--env",
            "00000000-0000-0000-0000-000000000000",
            "--reason",
            "abuse",
        ],
        vec![
            "ingest",
            "pause",
            "--env",
            environment,
            "--reason",
            "private-canary",
        ],
        vec!["ingest", "pause", "--env", environment, "--reason", "Abuse"],
        vec!["ingest", "resume", "--env", environment],
        vec![
            "ingest",
            "resume",
            "--reason",
            "incident",
            "--env",
            environment,
        ],
        vec!["ingest", "stop", "--env", environment, "--reason", "abuse"],
        vec![
            "ingest",
            "pause",
            "--env",
            environment,
            "--reason",
            "abuse",
            "--reason",
            "abuse",
        ],
    ] {
        let result = cli(&args, &[("METRILARK__OPERATOR_DB__PORT", "private-canary")]);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty(), "{args:?}");
        assert_eq!(result.stderr, b"invalid_arguments\n", "{args:?}");
    }
    for command in ["pause", "resume"] {
        let result = cli(
            &[
                "ingest",
                command,
                "--env",
                environment,
                "--reason",
                "maintenance",
            ],
            &[("METRILARK__OPERATOR_DB__PORT", "private-canary")],
        );
        assert!(!result.status.success(), "{command}");
        assert_eq!(
            result.stderr, b"operator_configuration_invalid\n",
            "{command}"
        );
        assert!(!String::from_utf8_lossy(&result.stdout).contains("private-"));
    }
}

/// 4-08 S15: `email unsuppress` takes the address only from stdin and checks
/// it before any secret or login is read; `email maintenance-notice` checks
/// its instant first. Neither echoes what it was given.
#[test]
fn email_commands_refuse_bad_input_before_configuration() {
    for args in [
        vec!["email"],
        vec!["email", "unsuppress", "private-canary@example.test"],
        vec![
            "email",
            "unsuppress",
            "--address",
            "private-canary@example.test",
        ],
        vec!["email", "maintenance-notice"],
        vec!["email", "maintenance-notice", "--start"],
        vec!["email", "maintenance-notice", "--start", "private-canary"],
        vec!["email", "maintenance-notice", "--start", "2027-01-14"],
        vec!["email", "suppress"],
    ] {
        let result = cli(&args, &[("METRILARK__OPERATOR_DB__PORT", "private-canary")]);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty(), "{args:?}");
        assert_eq!(result.stderr, b"invalid_arguments\n", "{args:?}");
    }
    // An empty stdin is no address: refused before the key file is read.
    let result = cli(
        &["email", "unsuppress"],
        &[("METRILARK__AUTH__SUPPRESSION_KEY__FILE", "/private-canary")],
    );
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert_eq!(result.stderr, b"invalid_address\n");
    let result = cli(
        &[
            "email",
            "maintenance-notice",
            "--start",
            "2027-01-14T01:00:00Z",
        ],
        &[("METRILARK__OPERATOR_DB__PORT", "private-canary")],
    );
    assert!(!result.status.success());
    assert_eq!(result.stderr, b"operator_configuration_invalid\n");
    assert!(!String::from_utf8_lossy(&result.stdout).contains("private-"));
}

fn cli_with_stdin(args: &[&str], overrides: &[(&str, &str)], stdin: &str) -> Output {
    use std::io::Write as _;
    let mut child = Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(args)
        .envs(overrides.iter().copied())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run CLI process");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("CLI output")
}

/// The address is checked, then the key file, then the login; none of the
/// three ever reaches the output.
#[test]
fn email_unsuppress_checks_address_key_then_login_without_echo() {
    let args = ["email", "unsuppress"];
    for (stdin, overrides, expected) in [
        ("private-canary\n", vec![], "invalid_address"),
        (
            "private-canary@example.test\nsecond@example.test\n",
            vec![],
            "invalid_address",
        ),
        (
            "private-canary@example.test\n",
            vec![],
            "suppression_key_invalid",
        ),
        (
            "private-canary@example.test\n",
            vec![(
                "METRILARK__AUTH__SUPPRESSION_KEY__FILE",
                "/private-canary/missing",
            )],
            "suppression_key_invalid",
        ),
    ] {
        let result = cli_with_stdin(&args, &overrides, stdin);
        assert!(!result.status.success(), "{stdin:?}");
        assert!(result.stdout.is_empty(), "{stdin:?}");
        assert_eq!(
            result.stderr,
            format!("{expected}\n").as_bytes(),
            "{stdin:?}"
        );
    }
    let key = std::env::temp_dir().join(format!("metrilark-s15-key-{}", std::process::id()));
    std::fs::write(&key, "fixture-suppression-key-000000000000000\n").expect("key file");
    let key_path = key.to_str().expect("utf-8 path");
    let result = cli_with_stdin(
        &args,
        &[
            ("METRILARK__AUTH__SUPPRESSION_KEY__FILE", key_path),
            ("METRILARK__OPERATOR_DB__PORT", "private-canary"),
        ],
        "private-canary@example.test\n",
    );
    std::fs::remove_file(&key).expect("remove key file");
    assert!(!result.status.success());
    assert_eq!(result.stderr, b"operator_configuration_invalid\n");
    assert!(!String::from_utf8_lossy(&result.stdout).contains("private-"));
}

/// 4-08 S19c: `rejoin` checks its arguments, then refuses before any
/// secret or connection while its adapters are unproven.
#[test]
fn rejoin_refuses_until_its_adapters_are_proven() {
    let rejoin = [
        "rejoin",
        "--slot",
        "a",
        "--operation",
        "00000000-0000-0000-0000-000000000050",
        "--assignment",
        "00000000-0000-0000-0000-000000000041",
    ];
    for (args, overrides, expected) in [
        (&["rejoin"][..], &[][..], "invalid_arguments"),
        (&rejoin[..3], &[][..], "invalid_arguments"),
        (&rejoin[..], &[][..], "rejoin_nodes_unconfigured"),
        (
            &rejoin[..],
            &[("METRILARK__ENV", "development")][..],
            "rejoin_nodes_unconfigured",
        ),
        // D5: the dry run is refused outside development and test, before
        // the deployed refusal, and the provider name is checked.
        (
            &rejoin[..],
            &[
                ("METRILARK__ENV", "staging"),
                ("METRILARK__FENCING__PROVIDER", "dry-run"),
            ][..],
            "fencing_provider_unavailable",
        ),
        (
            &rejoin[..],
            &[
                ("METRILARK__ENV", "development"),
                ("METRILARK__FENCING__PROVIDER", "private-canary"),
            ][..],
            "fencing_provider_invalid",
        ),
        (
            &rejoin[..],
            &[
                ("METRILARK__ENV", "production"),
                ("METRILARK__JOURNAL_DB__PASSWORD_FILE", "/unreadable"),
            ][..],
            "rejoin_adapter_unproven",
        ),
        (
            &rejoin[..],
            &[("METRILARK__ENV", "staging")][..],
            "rejoin_adapter_unproven",
        ),
        (
            &rejoin[..],
            &[("METRILARK__ENV", "private-canary")][..],
            "rejoin_configuration_invalid",
        ),
    ] {
        let result = cli(args, overrides);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty(), "{args:?}");
        assert_eq!(
            result.stderr,
            format!("{expected}\n").as_bytes(),
            "{args:?}"
        );
    }
}

/// `org set-plan` checks its arguments before reading any configuration, names
/// an unsupported plan, and never echoes them.
#[test]
fn org_set_plan_refuses_bad_arguments_before_configuration() {
    let organization = "0190f1e2-7c4d-7a00-8000-000000000001";
    let nil = "00000000-0000-0000-0000-000000000000";
    let long = "x".repeat(257);
    let run = |org: &str, plan: &str, reason: &str| {
        cli(
            &[
                "org", "set-plan", "--org", org, "--plan", plan, "--reason", reason,
            ],
            &[("METRILARK__OPERATOR_DB__PORT", "private-canary")],
        )
    };
    for (org, plan, reason, code) in [
        ("private-canary", "internal", "test", "invalid_arguments"),
        (nil, "internal", "test", "invalid_arguments"),
        (organization, "internal", " ", "invalid_arguments"),
        (organization, "internal", &long, "invalid_arguments"),
        (organization, "trial", "test", "plan_not_supported"),
        (organization, "paid_1m", "test", "plan_not_supported"),
        (organization, "Internal", "test", "plan_not_supported"),
    ] {
        let result = run(org, plan, reason);
        assert!(!result.status.success(), "{plan} {code}");
        assert!(result.stdout.is_empty(), "{plan} {code}");
        assert_eq!(result.stderr, format!("{code}\n").as_bytes(), "{plan}");
    }
    for args in [
        vec!["org", "set-plan"],
        vec![
            "org",
            "set-plan",
            "--org",
            organization,
            "--plan",
            "internal",
        ],
    ] {
        let result = cli(&args, &[]);
        assert!(!result.status.success(), "{args:?}");
        assert_eq!(result.stderr, b"invalid_arguments\n", "{args:?}");
    }
    // Valid arguments reach the configuration, which this port breaks.
    let result = run(organization, "internal", "test");
    assert!(!result.status.success());
    assert_ne!(result.stderr, b"invalid_arguments\n");
    assert!(!String::from_utf8_lossy(&result.stderr).contains("private-canary"));
}
