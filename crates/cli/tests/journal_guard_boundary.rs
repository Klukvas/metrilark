//! `metrilark journal-guard` (2-01 S4): its own identity and settings only;
//! configuration errors are static codes without reflected values. Events
//! are JSON log lines on stdout with catalog messages (4-08 S5); the gauges
//! are on the loopback `/metrics` (4-08 D-4).
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn cli(args: &[&str], overrides: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(args)
        .envs(overrides.iter().copied())
        .output()
        .expect("run journal guard CLI")
}

const VALID: [(&str, &str); 4] = [
    ("METRILARK__JOURNAL_GUARD_DB__HOST", "127.0.0.1"),
    ("METRILARK__JOURNAL_GUARD_DB__PORT", "5432"),
    (
        "METRILARK__JOURNAL_GUARD_DB__PASSWORD",
        "private-password-canary",
    ),
    (
        "METRILARK__JOURNAL_GUARD__PGDATA_PATH",
        "/var/lib/postgresql/data",
    ),
];

#[test]
fn help_and_extra_arguments_never_load_settings() {
    let output = cli(
        &["journal-guard", "--help"],
        &[("METRILARK__JOURNAL_GUARD_DB__PORT", "invalid")],
    );
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("METRILARK__JOURNAL_GUARD_DB"));
    assert!(help.contains("METRILARK__JOURNAL_GUARD__PGDATA_PATH"));
    assert!(output.stderr.is_empty());
    let output = cli(&["journal-guard", "postgres://private-canary"], &[]);
    assert!(!output.status.success());
    assert_eq!(output.stderr, b"invalid_arguments\n");
    assert!(output.stdout.is_empty());
}

#[test]
fn invalid_settings_fail_with_static_codes() {
    let without = |key: &str| -> Vec<(&str, &str)> {
        VALID
            .iter()
            .copied()
            .filter(|(name, _)| *name != key)
            .collect()
    };
    let with = |key: &'static str, value: &'static str| -> Vec<(&'static str, &'static str)> {
        let mut values = without(key);
        values.push((key, value));
        values
    };
    for (overrides, expected) in [
        (
            without("METRILARK__JOURNAL_GUARD__PGDATA_PATH"),
            "journal_guard_configuration_invalid",
        ),
        (
            with(
                "METRILARK__JOURNAL_GUARD__PGDATA_PATH",
                "relative/private-canary",
            ),
            "journal_guard_configuration_invalid",
        ),
        (
            with("METRILARK__JOURNAL_GUARD_DB__PORT", "private-canary"),
            "journal_guard_configuration_invalid",
        ),
        (
            with("METRILARK__JOURNAL_GUARD_DB__MAX_CONNECTIONS", "2"),
            "journal_guard_configuration_invalid",
        ),
        (
            without("METRILARK__JOURNAL_GUARD_DB__PASSWORD"),
            "journal_guard_credentials_invalid",
        ),
    ] {
        let output = cli(&["journal-guard"], &overrides);
        assert!(!output.status.success(), "{expected}");
        // One format for journal-guard: the fatal code is an event line.
        let stdout = String::from_utf8(output.stdout).expect("UTF-8");
        let lines: Vec<Value> = stdout.lines().map(json).collect();
        assert_eq!(lines.len(), 1, "{stdout}");
        let exit = &lines[0];
        assert_eq!(
            (&exit["level"], &exit["code"], &exit["reason"]),
            (
                &Value::from("ERROR"),
                &Value::from("journal_guard_exit"),
                &Value::from(expected)
            ),
            "{stdout}"
        );
        assert_eq!(exit["message"], "journal guard refused to run");
        assert!(!stdout.contains("private-"), "{stdout}");
        assert!(output.stderr.is_empty());
    }
}

fn json(line: &str) -> Value {
    serde_json::from_str(line).unwrap_or_else(|_| panic!("JSON log line: {line}"))
}

/// The first line logged with `code`, waiting up to 10 s.
fn await_code(lines: &mpsc::Receiver<String>, seen: &mut Vec<Value>, code: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(line) = seen.iter().find(|line| line["code"] == code) {
            return line.clone();
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match lines.recv_timeout(left) {
            Ok(line) => seen.push(json(&line)),
            Err(_) => panic!("{code} missing: {seen:?}"),
        }
    }
}

fn scrape(addr: &str) -> String {
    let mut stream = TcpStream::connect(addr).expect("ops listener");
    stream
        .write_all(b"GET /metrics HTTP/1.1\r\nHost: guard\r\nConnection: close\r\n\r\n")
        .expect("request");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("response");
    response
}

/// The USER override itself is unit-tested in `settings.rs`; this process
/// test checks the start event, the loopback `/metrics`, retries without
/// reflection and SIGTERM.
#[test]
fn start_event_metrics_retry_and_graceful_stop_without_reflection() {
    // An unreachable port: the guard keeps retrying its session check.
    let mut child = Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .arg("journal-guard")
        .envs(VALID)
        // A test-hooks build refuses to start without a deploy environment (G-26).
        .env("METRILARK__ENV", "test")
        .env("METRILARK__JOURNAL_GUARD_DB__PORT", "1")
        .env("METRILARK__JOURNAL_GUARD_DB__USER", "postgres")
        .env("METRILARK__JOURNAL_GUARD_DB__ACQUIRE_TIMEOUT_MS", "100")
        .env("METRILARK__JOURNAL_GUARD__OPS_LISTEN_ADDR", "127.0.0.1:0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let stdout = child.stdout.take().expect("stdout");
    let (sender, lines) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let line = line.expect("UTF-8 line");
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut seen = Vec::new();
    let started = await_code(&lines, &mut seen, "journal_guard_started");
    assert_eq!(started["guard_entry_ms"], 10_000, "{started}");
    assert_eq!(started["message"], "journal guard started");
    let listening = seen
        .iter()
        .find(|line| line["message"] == "listening" && line["listener"] == "ops")
        .expect("ops listener logged before the guard starts");
    let addr = listening["local_addr"].as_str().expect("address");
    assert!(addr.starts_with("127.0.0.1:"), "{addr}");
    let metrics = scrape(addr);
    assert!(metrics.starts_with("HTTP/1.1 200"), "{metrics}");
    for gauge in [
        "journal_guard_heartbeat_timestamp_seconds 0",
        "journal_guard_sync_standby_empty_seconds 0",
        "journal_guard_degraded 0",
        "journal_guard_degraded_since_timestamp_seconds 0",
    ] {
        assert!(
            metrics.lines().any(|line| line == gauge),
            "{gauge}: {metrics}"
        );
    }
    let failed = await_code(&lines, &mut seen, "journal_guard_step_failed");
    assert_eq!(failed["guard_step"], "session", "{failed}");
    // SIGTERM through the shell-free kill(1) keeps the test free of unsafe code.
    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("kill");
    assert!(status.success());
    let output = child.wait_with_output().expect("wait");
    assert!(output.status.success(), "graceful stop on SIGTERM");
    reader.join().expect("reader");
    seen.extend(lines.try_iter().map(|line| json(&line)));
    let stopping = await_code(&lines, &mut seen, "journal_guard_stopping");
    assert_eq!(stopping["guard_signal"], "SIGTERM", "{stopping}");
    let text = seen.iter().map(Value::to_string).collect::<String>();
    assert!(!text.contains("private-"), "{text}");
    assert!(!text.contains("postgres"), "{text}");
    assert!(!text.contains("[redacted]"), "{text}");
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
}

/// G-26 (4-08 S5): `scripts/ci/release_features.py` builds `metrilark` with
/// `test-hooks` and requires these tests. Such a build refuses production,
/// an unset environment and the release-built local stand before it
/// connects or binds its ops listener.
#[cfg(feature = "test-hooks")]
mod test_hooks {
    use super::{VALID, cli, json};

    fn assert_refused(env: Option<&'static str>, reason: &str) {
        let mut overrides = VALID.to_vec();
        if let Some(env) = env {
            overrides.push(("METRILARK__ENV", env));
        }
        let output = cli(&["journal-guard"], &overrides);
        assert!(!output.status.success(), "{env:?}");
        let stdout = String::from_utf8(output.stdout).expect("UTF-8");
        let last = json(stdout.lines().last().expect("exit line"));
        assert_eq!(
            (&last["code"], &last["reason"]),
            (
                &serde_json::Value::from("journal_guard_exit"),
                &serde_json::Value::from(reason)
            ),
            "{stdout}"
        );
        assert!(!stdout.contains("\"listening\""), "nothing bound: {stdout}");
        assert!(!stdout.contains("journal_guard_started"), "{stdout}");
    }

    #[test]
    fn refuses_to_start_in_production() {
        assert_refused(Some("production"), "journal_guard_production_refused");
        assert_refused(None, "journal_guard_environment_required");
    }

    #[test]
    fn refuses_staging_local() {
        assert_refused(Some("staging-local"), "journal_guard_staging_local_refused");
    }
}
