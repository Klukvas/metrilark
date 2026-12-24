//! Runs the real `ingest` binary with unreachable dependencies.

fn key_file() -> String {
    let path = std::env::temp_dir().join(format!(
        "metrilark-ingest-key-{}-{}.bin",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::write(&path, [9u8; 32]).expect("fingerprint key");
    path.to_str().expect("utf-8 path").to_owned()
}

#[test]
fn serves_ops_endpoints_while_dependencies_are_down_and_stops_on_sigterm() {
    let key = key_file();
    let env = ops_env(&key);
    let mut command = metrilark_testkit::command(BIN);
    command
        .envs(metrilark_testkit::UNREACHABLE_DEPENDENCIES.iter().copied())
        .envs(env);
    let mut process = metrilark_testkit::Process::spawn(command);
    let ops = process.listener_addr("ops");
    let (status, body) = metrilark_testkit::get(ops, "/readyz");
    assert_eq!(status, 503, "{body}");
    let report: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(report["checks"]["journal_db"], "failed");
    // Cold start: no control-plane record was ever loaded, so nothing could
    // be served stale and the control database stays a hard check (ADR-0001
    // §13, addendum of 2026-12-21). A warm process reports it `degraded`.
    assert_eq!(report["checks"]["control_db"], "failed");
    assert_eq!(report["checks"]["journal_epoch"], "failed");
    assert_eq!(report["checks"]["salt_storage"], "failed");
    assert_eq!(metrilark_testkit::get(ops, "/healthz").0, 200);
    process.terminate();
    process.assert_stopped_cleanly("graceful shutdown");
}

const BIN: &str = env!("CARGO_BIN_EXE_ingest");

fn ops_env(key: &str) -> [(&str, &str); 3] {
    [
        ("METRILARK__INGEST__LISTEN_ADDR", "127.0.0.1:0"),
        ("METRILARK__INGEST__OPS_LISTEN_ADDR", "127.0.0.1:0"),
        ("METRILARK__INGEST__FINGERPRINT_KEY_FILE", key),
    ]
}

#[cfg(feature = "test-hooks")]
mod test_hooks {
    use super::{BIN, ops_env};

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
        let key = super::key_file();
        let env = ops_env(&key);
        let logs = metrilark_testkit::start_and_stop_in(BIN, "test", &env);
        assert!(
            logs.contains(metrilark_testkit::TEST_HOOKS_MARKER),
            "{logs}"
        );
    }
}

#[cfg(feature = "fake-providers")]
mod fake_providers {
    use super::{BIN, ops_env};
    use metrilark_testkit::assert_refuses_to_start;

    const KEY_VAR: &str = "METRILARK__BILLING__FAKE__SIGNING_KEY__VALUE";
    /// A synthetic test key of exactly 32 bytes.
    const TEST_KEY: &str = "fake-test-signing-key-32-bytes!!";

    /// The gate is the shared bootstrap's: ingest has no fake adapter, yet a
    /// build carrying the feature starts only where fakes may run.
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
        let key = super::key_file();
        let env: Vec<_> = ops_env(&key)
            .into_iter()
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

#[cfg(not(feature = "test-hooks"))]
#[test]
fn release_build_starts_in_production_without_the_marker() {
    let key = key_file();
    let mut env = ops_env(&key).to_vec();
    env.push(("METRILARK__INGEST__TRUSTED_PROXIES", "[\"127.0.0.1\"]"));
    env.push(("METRILARK__INGEST__JOURNAL_EPOCH", "1"));
    let logs = metrilark_testkit::start_and_stop_in(BIN, "production", &env);
    assert!(
        !logs.contains(metrilark_testkit::TEST_HOOKS_MARKER),
        "{logs}"
    );
}

/// Behind Caddy an empty proxy list hashes every visitor from one address.
#[cfg(not(feature = "test-hooks"))]
#[test]
fn deployed_build_refuses_to_start_without_trusted_proxies() {
    let key = key_file();
    for deployed in ["staging", "staging-local", "production"] {
        let mut command = metrilark_testkit::command(BIN);
        command
            .envs(metrilark_testkit::UNREACHABLE_DEPENDENCIES.iter().copied())
            .envs(ops_env(&key))
            .env("METRILARK__ENV", deployed)
            .env("METRILARK__INGEST__JOURNAL_EPOCH", "1");
        let mut process = metrilark_testkit::Process::spawn(command);
        assert_eq!(
            process.wait().code(),
            Some(metrilark_testkit::EXIT_CONFIG),
            "{deployed}"
        );
        let stdout = process.stdout();
        assert!(stdout.contains("ingest_trusted_proxies"), "{stdout}");
        assert!(
            !stdout.contains("\"listening\""),
            "nothing was bound: {stdout}"
        );
    }
}

/// What the sampler needs is known before any listener is bound: a wrong
/// value there would otherwise show up as 503 on every request of a process
/// that reports itself ready.
#[test]
fn a_sampler_that_cannot_be_configured_stops_the_start() {
    type Change = fn(&mut std::process::Command);
    let cases: [(&str, Change); 6] = [
        ("journal_sampler_db_user", |command| {
            command.env("METRILARK__JOURNAL_SAMPLER_DB__USER", "ingest_writer");
        }),
        ("journal_sampler_db", |command| {
            command.env_remove("METRILARK__JOURNAL_SAMPLER_DB__PASSWORD");
        }),
        ("budget_sampler_volume_bytes_missing", |command| {
            command.env_remove("METRILARK__JOURNAL_SAMPLER__VOLUME_BYTES");
        }),
        ("budget_sampler_volume_bytes_invalid", |command| {
            command.env("METRILARK__JOURNAL_SAMPLER__VOLUME_BYTES", "12");
        }),
        ("budget_sampler_instance_id_invalid", |command| {
            command.env_remove("METRILARK__JOURNAL_SAMPLER__INSTANCE_ID");
        }),
        ("budget_sampler_instance_id_invalid", |command| {
            command.env("METRILARK__JOURNAL_SAMPLER__INSTANCE_ID", "Ingest_1.a");
        }),
    ];
    let key = key_file();
    for (code, change) in cases {
        let mut command = metrilark_testkit::command(BIN);
        command
            .envs(metrilark_testkit::UNREACHABLE_DEPENDENCIES.iter().copied())
            .envs(ops_env(&key));
        change(&mut command);
        let mut process = metrilark_testkit::Process::spawn(command);
        assert_eq!(
            process.wait().code(),
            Some(metrilark_testkit::EXIT_CONFIG),
            "{code}"
        );
        let stdout = process.stdout();
        assert!(
            stdout.contains(&format!("\"error\":\"{code}\"")),
            "{code}: {stdout}"
        );
        assert!(
            !stdout.contains("\"listening\""),
            "{code}: nothing was bound: {stdout}"
        );
    }
}

/// An unreachable journal is not a reason to stop serving: the sampler says
/// so once and keeps trying, the process answers and stops on request.
#[test]
fn an_unreachable_journal_leaves_the_sampler_retrying_and_the_process_up() {
    let key = key_file();
    let mut command = metrilark_testkit::command(BIN);
    command
        .envs(metrilark_testkit::UNREACHABLE_DEPENDENCIES.iter().copied())
        .envs(ops_env(&key));
    let mut process = metrilark_testkit::Process::spawn(command);
    let ops = process.listener_addr("ops");
    let failed = "event=\"budget_sampler_step_failed\"";
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let (status, metrics) = metrilark_testkit::get(ops, "/metrics");
        assert_eq!(status, 200, "{metrics}");
        if metrics.contains(failed) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the sampler never reported the journal: {metrics}"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    // Two more cycles of the sampler: it is still the same one report.
    std::thread::sleep(std::time::Duration::from_secs(11));
    let (status, _) = metrilark_testkit::get(ops, "/healthz");
    assert_eq!(status, 200, "the process serves while the journal is away");

    process.terminate();
    process.assert_stopped_cleanly("graceful shutdown exits with 0");
    // Sampler events are catalog lines on stdout (4-08 S6); stderr has none.
    let stdout = process.stdout();
    let events: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("log line: {line}")))
        .collect();
    let named = |name: &str| events.iter().filter(|event| event["code"] == name).count();
    assert_eq!(named("budget_sampler_step_failed"), 1, "{stdout}");
    assert_eq!(named("budget_sampler_exit"), 0, "{stdout}");
    assert_eq!(named("budget_sampler_stopping"), 1, "{stdout}");
    let stderr = process.stderr();
    assert!(!stderr.contains("budget_sampler_"), "{stderr}");
}

#[test]
fn runtime_panic_is_safe_before_async_main() {
    metrilark_testkit::assert_runtime_panic_is_payload_free(env!("CARGO_BIN_EXE_ingest"));
}

#[test]
fn invalid_ingest_capacity_fails_before_any_bind() {
    let mut command = metrilark_testkit::command(BIN);
    command.env("METRILARK__INGEST__MAX_IN_FLIGHT", "0");
    let mut process = metrilark_testkit::Process::spawn(command);
    assert_eq!(process.wait().code(), Some(78));
    assert!(process.stderr().contains("ingest.max_in_flight"));
    assert!(!process.stdout().contains("\"listening\""));
}

#[test]
fn deployed_missing_epoch_and_small_control_pool_fail_before_any_bind() {
    for environment in ["staging", "staging-local", "production"] {
        // A build with test hooks refuses these two before it reads ingest settings.
        if environment != "staging" && cfg!(feature = "test-hooks") {
            continue;
        }
        for (epoch, expected) in [
            (None, "ingest_journal_epoch"),
            (Some("1"), "ingest_control_pool"),
        ] {
            let mut command = metrilark_testkit::command(BIN);
            command
                .env("METRILARK__ENV", environment)
                .env("METRILARK__CONTROL_DB__MAX_CONNECTIONS", "2");
            if let Some(epoch) = epoch {
                command.env("METRILARK__INGEST__JOURNAL_EPOCH", epoch);
            }
            let mut process = metrilark_testkit::Process::spawn(command);
            assert_eq!(process.wait().code(), Some(78));
            assert!(process.stderr().contains(expected), "{}", process.stderr());
            assert!(!process.stdout().contains("\"listening\""));
        }
    }
}

#[test]
fn configuration_refusal_keeps_exit_78_with_a_closed_stderr_pipe() {
    let (reader, writer) = std::io::pipe().expect("stderr pipe");
    drop(reader);
    let mut command = metrilark_testkit::command(BIN);
    command.env("METRILARK__ENV", "staging").stderr(writer);
    let output = command.output().expect("ingest");
    let stdout = String::from_utf8(output.stdout).expect("stdout");
    assert_eq!(output.status.code(), Some(78), "{stdout}");
    assert!(
        stdout.contains("\"code\":\"ingest_journal_epoch\""),
        "{stdout}"
    );
    assert!(!stdout.contains("\"message\":\"panic\""), "{stdout}");
    assert!(!stdout.contains("\"message\":\"listening\""), "{stdout}");
}
