//! Runs the real `worker` binary: ops listener only, no public router.

#[test]
fn serves_ops_endpoints_while_dependencies_are_down_and_stops_on_sigterm() {
    metrilark_testkit::assert_serves_ops_and_stops(
        env!("CARGO_BIN_EXE_worker"),
        &[
            ("METRILARK__WORKER__OPS_LISTEN_ADDR", "127.0.0.1:0"),
            ("METRILARK__CONTROL_DB__USER", "cp_janitor"),
        ],
        // The journal as the maintenance logs in: the writer's `journal_db`
        // is not a dependency of this process, and neither is the standby
        // while key rounds do not run.
        &[
            "clickhouse",
            "collector_db",
            "control_db",
            "cycle_alive",
            "deletion_runner_db",
            "journal_ledger_db",
            "journal_maint_db",
            "journal_worker_db",
            "ledger_db",
        ],
    );
}

const BIN: &str = env!("CARGO_BIN_EXE_worker");
const OPS_ENV: &[(&str, &str)] = &[
    ("METRILARK__WORKER__OPS_LISTEN_ADDR", "127.0.0.1:0"),
    ("METRILARK__CONTROL_DB__USER", "cp_janitor"),
];

#[cfg(feature = "test-hooks")]
mod test_hooks {
    use super::{BIN, OPS_ENV};

    #[test]
    fn refuses_to_start_in_production() {
        metrilark_testkit::assert_refuses_production(BIN);
    }

    /// D-2: the local stand runs a release build.
    #[test]
    fn refuses_staging_local() {
        let stderr = metrilark_testkit::assert_refuses_to_start(
            BIN,
            Some("staging-local"),
            &[],
            "test-hooks",
        );
        assert!(stderr.contains("staging_local_refused"), "{stderr}");
    }

    #[test]
    fn announces_the_build_outside_production() {
        let logs = metrilark_testkit::start_and_stop_in(BIN, "test", OPS_ENV);
        assert!(
            logs.contains(metrilark_testkit::TEST_HOOKS_MARKER),
            "{logs}"
        );
    }
}

#[cfg(feature = "fake-providers")]
mod fake_providers {
    use super::{BIN, OPS_ENV};
    use metrilark_testkit::assert_refuses_to_start;

    const KEY_VAR: &str = "METRILARK__BILLING__FAKE__SIGNING_KEY__VALUE";
    /// A synthetic test key of exactly 32 bytes.
    const TEST_KEY: &str = "fake-test-signing-key-32-bytes!!";

    /// The gate is the shared bootstrap's, before the journal mode is read.
    #[test]
    fn refuses_to_start_outside_test_env() {
        for (env, code) in [
            (Some("production"), "environment_refused"),
            (Some("staging"), "environment_refused"),
            (Some("development"), "environment_refused"),
            (None, "environment_required"),
        ] {
            let stderr =
                assert_refuses_to_start(BIN, env, &[(KEY_VAR, TEST_KEY)], "fake-providers");
            assert!(stderr.contains(code), "{env:?}: {stderr}");
        }
    }

    #[test]
    fn announces_the_build_in_test() {
        let env: Vec<_> = OPS_ENV
            .iter()
            .copied()
            .chain([(KEY_VAR, TEST_KEY)])
            .collect();
        let logs = metrilark_testkit::start_and_stop_in(BIN, "test", &env);
        assert!(
            logs.contains(metrilark_testkit::FAKE_PROVIDERS_MARKER),
            "{logs}"
        );
        assert!(!logs.contains(TEST_KEY), "the key stays out of logs");
    }
}

/// The worker in production needs key rounds, file secrets and the host's
/// journal slots. The rotator is the same release binary and depends on none
/// of them, so it carries the check of a release build that starts in
/// production.
#[cfg(not(feature = "test-hooks"))]
#[test]
fn release_build_starts_in_production_without_the_marker() {
    let binary = salt_rotator_binary("release");
    let mut command = metrilark_testkit::command(binary.to_str().expect("path"));
    command
        .envs(metrilark_testkit::UNREACHABLE_DEPENDENCIES.iter().copied())
        .env("METRILARK__SALT_ROTATOR__OPS_LISTEN_ADDR", "127.0.0.1:0")
        .env("METRILARK__CONTROL_DB__USER", "salt_rotator")
        .env("METRILARK__ENV", "production")
        .env_remove("METRILARK__JOURNAL_MAINT__ROUNDS");
    let mut process = metrilark_testkit::Process::spawn(command);
    process.listener_addr("ops");
    process.terminate();
    assert!(process.wait().success(), "binary stopped cleanly");
    let logs = process.stdout();
    assert!(logs.contains("\"service\":\"salt-rotator\""), "{logs}");
    assert!(
        !logs.contains(metrilark_testkit::TEST_HOOKS_MARKER),
        "{logs}"
    );
}

/// One start of the worker with the journal mode under test; `None` leaves the
/// mode unset.
fn start_with_rounds(env: &str, rounds: Option<&str>) -> metrilark_testkit::Process {
    metrilark_testkit::Process::spawn(rounds_command(env, rounds))
}

fn rounds_command(env: &str, rounds: Option<&str>) -> std::process::Command {
    let mut command = metrilark_testkit::command(BIN);
    command
        .envs(metrilark_testkit::UNREACHABLE_DEPENDENCIES.iter().copied())
        .envs(OPS_ENV.iter().copied())
        .env("METRILARK__ENV", env);
    match rounds {
        Some(mode) => command.env("METRILARK__JOURNAL_MAINT__ROUNDS", mode),
        None => command.env_remove("METRILARK__JOURNAL_MAINT__ROUNDS"),
    };
    if env == "staging-local" {
        exports_secrets_from_files(&mut command);
    }
    command
}

/// A deployed environment refuses inline secrets, and the worker builds its
/// exports client (4-06 S20) and the runner's copy client (S21) at start:
/// the stand reads their keys from files.
fn exports_secrets_from_files(command: &mut std::process::Command) {
    let dir = std::env::temp_dir().join(format!("metrilark-worker-process-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("secret dir");
    for section in ["EXPORTS", "LIFECYCLE_COPY"] {
        for (field, value) in [
            ("ACCESS_KEY_ID", "GKfakefakefakefakefakefake"),
            ("SECRET_ACCESS_KEY", "fake-test-s3-secret"),
        ] {
            let path = dir.join(format!("{section}_{field}").to_lowercase());
            std::fs::write(&path, value).expect("secret file");
            command
                .env_remove(format!("METRILARK__{section}__{field}__VALUE"))
                .env(format!("METRILARK__{section}__{field}__FILE"), &path);
        }
    }
}

/// A worker without journal maintenance looks healthy until the leaves ahead
/// run out, and key rounds on a host that does not say which journal slots it
/// carries cannot place their phases (4-07 S19b). Neither may start: the
/// whole worker stops with its own code.
#[test]
fn a_journal_mode_that_cannot_be_served_stops_the_start() {
    const MISSING: &str = "journal_maint_rounds_missing";
    const FORWARD_ONLY: &str = "journal_maint_forward_only_refused";
    const ROUNDS: &str = "journal_maint_local_slots_missing";
    let mut cases = vec![
        ("development", None, MISSING),
        ("test", None, MISSING),
        ("staging", None, MISSING),
        ("development", Some("enabled"), ROUNDS),
        ("test", Some("enabled"), ROUNDS),
        ("staging", Some("enabled"), ROUNDS),
        ("staging", Some("forward_only"), FORWARD_ONLY),
    ];
    // `enabled` without `local_slots` is what the rendered staging and
    // production workers carry until the readback launcher (4-09 S13, 4-08
    // S19): the first primary phase without an actor would close admission.
    // A build with test hooks refuses production and the stand before it
    // reads the mode.
    if cfg!(not(feature = "test-hooks")) {
        cases.extend([
            ("staging-local", None, MISSING),
            ("staging-local", Some("enabled"), ROUNDS),
            ("production", None, MISSING),
            ("production", Some("enabled"), ROUNDS),
            ("production", Some("forward_only"), FORWARD_ONLY),
        ]);
    }
    for (env, rounds, code) in cases {
        let mut process = start_with_rounds(env, rounds);
        assert_eq!(
            process.wait().code(),
            Some(metrilark_testkit::EXIT_CONFIG),
            "{env} {rounds:?}"
        );
        let stdout = process.stdout();
        assert!(
            stdout.contains(&format!("\"error\":\"{code}\"")),
            "{env} {rounds:?}: {stdout}"
        );
        assert!(
            !stdout.contains("\"listening\""),
            "{env} {rounds:?}: nothing was bound: {stdout}"
        );
    }
}

/// 4-07 S19b: `enabled` with the host's slots starts in every environment;
/// which role each slot plays is read from the journal on every pass.
#[test]
fn worker_rounds_enabled_with_node_aware_standby() {
    let mut envs = vec!["development", "test"];
    if cfg!(not(feature = "test-hooks")) {
        envs.push("staging-local");
    }
    for env in envs {
        for slots in ["slot_a", "slot_b", "both"] {
            let mut command = rounds_command(env, Some("enabled"));
            command.env("METRILARK__JOURNAL_MAINT__LOCAL_SLOTS", slots);
            let mut process = metrilark_testkit::Process::spawn(command);
            process.listener_addr("ops");
            process.terminate();
            assert!(process.wait().success(), "{env} {slots}: graceful shutdown");
        }
    }
}

const FORWARD_ONLY_TEMPORARY: &str = "\"code\":\"journal_maint_forward_only_temporary\"";

/// 4-14 S4: the stand's worker runs `forward_only` — a temporary allowance
/// until it runs in the slot containers (4-14, after 4-07 S19b) — and says
/// so at WARN on every start. Staging and production keep refusing it (the case table above).
#[cfg(not(feature = "test-hooks"))]
#[test]
fn staging_local_starts_forward_only_with_a_loud_warning() {
    let mut process = start_with_rounds("staging-local", Some("forward_only"));
    process.listener_addr("ops");
    process.terminate();
    assert!(process.wait().success(), "graceful shutdown exits with 0");
    let logs = process.stdout();
    let warning = logs
        .lines()
        .find(|line| line.contains(FORWARD_ONLY_TEMPORARY))
        .unwrap_or_else(|| panic!("no temporary forward_only warning: {logs}"));
    assert!(warning.contains("\"level\":\"WARN\""), "{warning}");
    assert!(
        warning.contains("forward_only in staging-local: a temporary allowance"),
        "{warning}"
    );
}

/// Every grant of the maintenance belongs to `journal_maint`: another login
/// is known to be wrong before anything is bound. Night retention is the same
/// for `cp_collector`.
#[test]
fn a_foreign_login_of_the_maintenance_stops_the_start() {
    for (section, user, code) in [
        ("JOURNAL_MAINT_DB", "ingest_writer", "journal_maint_db_user"),
        (
            "JOURNAL_MAINT_STANDBY_DB",
            "ingest_writer",
            "journal_maint_standby_db_user",
        ),
        ("COLLECTOR_DB", "cp_janitor", "collector_db_user"),
        // 4-06 S21: the runner's grants belong to `cp_deletion_runner` only.
        (
            "DELETION_RUNNER_DB",
            "cp_janitor",
            "deletion_runner_db_user",
        ),
        // 3-02 S1: consumer section refuses the writer's login and any other role.
        (
            "JOURNAL_WORKER_DB",
            "ingest_writer",
            "journal_worker_db_user",
        ),
        (
            "JOURNAL_WORKER_DB",
            "journal_maint",
            "journal_worker_db_user",
        ),
        (
            "JOURNAL_LEDGER_DB",
            "worker_reader",
            "journal_ledger_db_user",
        ),
        ("LEDGER_DB", "cp_collector", "ledger_db_user"),
    ] {
        let mut command = metrilark_testkit::command(BIN);
        command
            .envs(metrilark_testkit::UNREACHABLE_DEPENDENCIES.iter().copied())
            .envs(OPS_ENV.iter().copied())
            .env(format!("METRILARK__{section}__USER"), user);
        let mut process = metrilark_testkit::Process::spawn(command);
        assert_eq!(
            process.wait().code(),
            Some(metrilark_testkit::EXIT_CONFIG),
            "{section}"
        );
        let stdout = process.stdout();
        assert!(
            stdout.contains(&format!("\"error\":\"{code}\"")),
            "{section}: {stdout}"
        );
        assert!(
            !stdout.contains("\"listening\""),
            "{section}: nothing was bound: {stdout}"
        );
    }
}

/// With the journal away the maintenance reports each of its two tasks once
/// and keeps trying; the janitor and the ops endpoints are not affected. The
/// same two lines are what `scripts/ci/cp_compat.py` lets an N-1 worker print.
#[test]
fn forward_only_maintenance_survives_an_unreachable_journal() {
    for env in ["development", "test"] {
        let mut process = start_with_rounds(env, Some("forward_only"));
        let ops = process.listener_addr("ops");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let (status, metrics) = metrilark_testkit::get(ops, "/metrics");
            assert_eq!(status, 200, "{metrics}");
            let reported = metrics.lines().any(|line| {
                line.starts_with("journal_task_events_total{")
                    && line.contains("event=\"journal_runtime_step_failed\"")
                    && line.ends_with(" 2")
            });
            if reported {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{env}: both tasks report the journal: {metrics}"
            );
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        // Several more passes: a failure that lasts is still one report.
        std::thread::sleep(std::time::Duration::from_secs(4));
        process.terminate();
        assert!(
            process.wait().success(),
            "{env}: graceful shutdown exits with 0"
        );

        let logs = process.stdout();
        assert!(
            logs.contains("\"code\":\"auth_janitor_failed\""),
            "{env}: the janitor ran its pass: {logs}"
        );
        assert!(
            !logs.contains(FORWARD_ONLY_TEMPORARY),
            "{env}: forward_only is no allowance here: {logs}"
        );
        // Retention uses an unreachable collector_db (compat-shaped). Outside
        // 03:00–04:00 UTC it must not query and therefore must not log
        // retention_job_failed; inside the window a failure is expected, as
        // with the janitor when its DB is down — no failure_events whitelist.
        let utc_hour = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs()
            / 3600
            % 24;
        if utc_hour != 3 {
            assert!(
                !logs.contains("\"code\":\"retention_job_failed\""),
                "{env}: retention stays quiet outside its window: {logs}"
            );
        }
        // Runtime and cleanup events are catalog lines on stdout (4-08 S6);
        // stderr keeps only the closed lines of lifecycle events.
        let stderr = process.stderr();
        let lifecycle: Vec<serde_json::Value> = stderr
            .lines()
            .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("event line: {line}")))
            .collect();
        assert!(
            lifecycle.iter().all(|event| event["level"] != "error"),
            "{env}: {stderr}"
        );
        let events: Vec<serde_json::Value> = logs
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|event| {
                event["code"].as_str().is_some_and(|code| {
                    code.starts_with("journal_runtime_") || code.starts_with("journal_cleanup_")
                })
            })
            .collect();
        let mut failed: Vec<(&str, &str, bool)> = events
            .iter()
            .filter(|event| event["level"] == "ERROR")
            .map(|event| {
                assert_eq!(event["code"], "journal_runtime_step_failed", "{logs}");
                (
                    event["journal_runtime_task"].as_str().expect("task"),
                    event["journal_runtime_step"].as_str().expect("step"),
                    event.get("sqlstate").is_none(),
                )
            })
            .collect();
        failed.sort_unstable();
        // `ABSENT_JOURNAL` of scripts/ci/cp_compat.py is this list.
        assert_eq!(
            failed,
            [
                ("journal_cleanup", "acquire", true),
                ("journal_lifecycle", "leader_ownership", true)
            ],
            "{env}: {logs}"
        );
        assert!(
            events
                .iter()
                .any(|event| event["code"] == "journal_runtime_stopping"),
            "{env}: {logs}"
        );
    }
}

#[test]
fn runtime_panic_is_safe_before_async_main() {
    metrilark_testkit::assert_runtime_panic_is_payload_free(env!("CARGO_BIN_EXE_worker"));
}

/// The rotator is the worker binary under the name `salt-rotator`. Tests run
/// in parallel, so each one links it in a directory of its own.
fn salt_rotator_binary(test: &str) -> std::path::PathBuf {
    let directory = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    std::fs::create_dir_all(&directory).expect("directory of the link");
    let binary = directory.join("salt-rotator");
    // A link left by an earlier run may point at a binary that was rebuilt elsewhere.
    let _ = std::fs::remove_file(&binary);
    std::os::unix::fs::symlink(BIN, &binary).expect("link the worker binary");
    binary
}

#[test]
fn salt_rotator_mode_serves_its_own_ops_port_and_reports_failed_cycles() {
    let binary = salt_rotator_binary("ops-port");
    let mut command = metrilark_testkit::command(binary.to_str().expect("path"));
    command
        .envs(metrilark_testkit::UNREACHABLE_DEPENDENCIES.iter().copied())
        // Only the rotator's own address is set: the worker's default port
        // stays free for a worker on the same node.
        .env("METRILARK__SALT_ROTATOR__OPS_LISTEN_ADDR", "127.0.0.1:0")
        .env("METRILARK__CONTROL_DB__USER", "salt_rotator")
        .env("METRILARK__CONTROL_DB__ACQUIRE_TIMEOUT_MS", "200")
        .env("METRILARK__READINESS__PROBE_TIMEOUT_MS", "3000");
    let mut process = metrilark_testkit::Process::spawn(command);
    let ops = process.listener_addr("ops");
    assert_ne!(ops.port(), 9182, "the rotator bound the worker's address");

    let (status, body) = metrilark_testkit::get(ops, "/readyz");
    assert_eq!(status, 503, "{body}");
    // No journal and no ClickHouse: the rotator talks to the control plane only.
    assert!(body.contains("\"control_db\":\"failed\""), "{body}");
    assert!(
        !body.contains("journal_db") && !body.contains("clickhouse"),
        "{body}"
    );

    // The first cycle starts at once and cannot connect.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let failed = "salt_rotator_cycles_total{result=\"failed\"} 1";
    let connect = "salt_rotator_failures_total{reason=\"connect\"} 1";
    loop {
        let (_, metrics) = metrilark_testkit::get(ops, "/metrics");
        if metrics.contains(failed) && metrics.contains(connect) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no failed cycle in /metrics: {metrics}"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    process.terminate();
    assert!(process.wait().success(), "graceful shutdown exits with 0");
    let logs = process.stdout();
    assert!(logs.contains("\"service\":\"salt-rotator\""), "{logs}");
    let failure = logs
        .lines()
        .find(|line| line.contains("\"message\":\"salt rotator cycle failed\""))
        .unwrap_or_else(|| panic!("a failed cycle is logged: {logs}"));
    for field in [
        "\"level\":\"WARN\"",
        "\"code\":\"salt_rotator_cycle_failed\"",
        "\"reason\":\"connect\"",
    ] {
        assert!(failure.contains(field), "{field} in {failure}");
    }
}
