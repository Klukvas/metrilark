//! Helpers for tests that run a real binary: spawn it with a clean
//! environment, find its ops listener from the JSON logs, send plain HTTP/1.1
//! requests, stop it with SIGTERM. Test-only: panics instead of returning
//! errors, because a broken harness should fail the test loudly.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[cfg(feature = "fake-google")]
pub mod fake_google;
#[cfg(feature = "fake-provider")]
pub mod fake_provider;
pub mod recorder;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const EXIT_CONFIG: i32 = 78;
const TIMEOUT: Duration = Duration::from_secs(20);

/// Environment that keeps every dependency unreachable, so readiness fails
/// fast and no developer database is touched.
pub const UNREACHABLE_DEPENDENCIES: &[(&str, &str)] = &[
    ("METRILARK__CONTROL_DB__PORT", "1"),
    ("METRILARK__CONTROL_DB__USER", "cp_api"),
    ("METRILARK__CONTROL_DB__PASSWORD", "unused"),
    ("METRILARK__COLLECTOR_DB__PORT", "1"),
    ("METRILARK__COLLECTOR_DB__PASSWORD", "unused"),
    ("METRILARK__JOURNAL_DB__PORT", "1"),
    ("METRILARK__JOURNAL_DB__PASSWORD", "unused"),
    // The journal jobs of ingest and worker log in on their own: without
    // these they would reach the developer's journal on the default ports.
    ("METRILARK__JOURNAL_SAMPLER_DB__PORT", "1"),
    ("METRILARK__JOURNAL_SAMPLER_DB__PASSWORD", "unused"),
    ("METRILARK__JOURNAL_MAINT_DB__PORT", "1"),
    ("METRILARK__JOURNAL_MAINT_DB__PASSWORD", "unused"),
    ("METRILARK__JOURNAL_MAINT_STANDBY_DB__PORT", "1"),
    ("METRILARK__JOURNAL_MAINT_STANDBY_DB__PASSWORD", "unused"),
    ("METRILARK__JOURNAL_WORKER_DB__PORT", "1"),
    ("METRILARK__JOURNAL_WORKER_DB__PASSWORD", "unused"),
    ("METRILARK__JOURNAL_LEDGER_DB__PORT", "1"),
    ("METRILARK__JOURNAL_LEDGER_DB__PASSWORD", "unused"),
    ("METRILARK__LEDGER_DB__PORT", "1"),
    ("METRILARK__LEDGER_DB__PASSWORD", "unused"),
    ("METRILARK__CLICKHOUSE__URL", "http://127.0.0.1:1"),
    ("METRILARK__CLICKHOUSE__PASSWORD", "unused"),
    ("METRILARK__CLICKHOUSE_BUILDER__URL", "http://127.0.0.1:1"),
    ("METRILARK__CLICKHOUSE_BUILDER__PASSWORD", "unused"),
    ("METRILARK__CLICKHOUSE_QUERY__URL", "http://127.0.0.1:1"),
    ("METRILARK__CLICKHOUSE_QUERY__PASSWORD", "unused"),
    // The worker's deletion runner (4-06 S21).
    ("METRILARK__DELETION_RUNNER_DB__PORT", "1"),
    ("METRILARK__DELETION_RUNNER_DB__PASSWORD", "unused"),
    ("METRILARK__CLICKHOUSE_MAINT__URL", "http://127.0.0.1:1"),
    ("METRILARK__CLICKHOUSE_MAINT__PASSWORD", "unused"),
];

/// A command for `binary` with an empty environment and piped output.
pub fn command(binary: &str) -> Command {
    let mut command = Command::new(binary);
    command
        .env_clear()
        // Explicit, so a build with test hooks starts too (deploy.rs).
        .env("METRILARK__ENV", "test")
        .env("RUST_LOG", "info")
        // Explicit fake auth configuration for unreachable-dependency process fixtures.
        .env("METRILARK__AUTH__ORIGIN", "http://127.0.0.1")
        .env("METRILARK__AUTH__MASTER_KID", "1")
        .env(
            "METRILARK__AUTH__MASTER__VALUE",
            "fake-test-master-key-32-characters-minimum",
        )
        .env("METRILARK__AUTH__PEPPER_KID", "1")
        .env(
            "METRILARK__AUTH__PEPPER__VALUE",
            "fake-test-pepper-key-32-characters-minimum",
        )
        .env(
            "METRILARK__AUTH__SUPPRESSION_KEY__VALUE",
            "fake-test-suppression-key-32-characters",
        )
        .env("METRILARK__AUTH__SMTP__HOST", "127.0.0.1")
        .env("METRILARK__AUTH__SMTP__PORT", "1")
        .env("METRILARK__AUTH__SMTP__FROM", "test@example.test")
        .env("METRILARK__AUTH__SMTP__STARTTLS", "false")
        // The budget sampler has no built-in identity or volume size: ingest
        // refuses to start without them.
        .env("METRILARK__JOURNAL_SAMPLER__INSTANCE_ID", "testkit")
        .env("METRILARK__JOURNAL_SAMPLER__VOLUME_BYTES", "1099511627776")
        // The worker's journal maintenance has no default mode either; key
        // rounds need actors on the journal nodes, which a test never has.
        .env("METRILARK__JOURNAL_MAINT__ROUNDS", "forward_only")
        // The lifecycle/ copy client is built at start and never reached here.
        .env("METRILARK__LIFECYCLE_COPY__ENDPOINT", "http://127.0.0.1:1")
        .env("METRILARK__LIFECYCLE_COPY__BUCKET", "evidence")
        .env("METRILARK__LIFECYCLE_COPY__REGION", "garage")
        .env(
            "METRILARK__LIFECYCLE_COPY__ACCESS_KEY_ID__VALUE",
            "GKfakefakefakefakefakefake",
        )
        .env(
            "METRILARK__LIFECYCLE_COPY__SECRET_ACCESS_KEY__VALUE",
            "fake-test-copy-secret",
        )
        // The exports bucket is unreachable too: the API starts, its export
        // jobs wait for a bucket check that never passes.
        .env("METRILARK__EXPORTS__ENDPOINT", "http://127.0.0.1:1")
        .env("METRILARK__EXPORTS__BUCKET", "exports")
        .env("METRILARK__EXPORTS__REGION", "garage")
        .env(
            "METRILARK__EXPORTS__ACCESS_KEY_ID__VALUE",
            "GKfakefakefakefakefakefake",
        )
        .env(
            "METRILARK__EXPORTS__SECRET_ACCESS_KEY__VALUE",
            "fake-test-exports-secret",
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Exercises runtime construction in the real binary before configuration or listeners.
pub fn assert_runtime_panic_is_payload_free(binary: &str) {
    const CANARY: &str = "canary_opaque_tokio_worker_threads";
    let mut invocation = command(binary);
    invocation.env("TOKIO_WORKER_THREADS", CANARY);
    let mut process = Process::spawn(invocation);
    assert!(!process.wait().success(), "invalid runtime input must fail");
    let stdout = process.stdout();
    let stderr = process.stderr();
    assert!(
        !stdout.contains(CANARY) && !stderr.contains(CANARY),
        "runtime panic leaked payload: stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(stdout.is_empty(), "subscriber is not initialized: {stdout}");
    assert!(
        stderr.starts_with("panic at ") && stderr.lines().count() == 1,
        "{stderr}"
    );
    assert!(
        stderr
            .trim()
            .rsplit_once(':')
            .is_some_and(|(_, line)| line.parse::<u32>().is_ok()),
        "{stderr}"
    );
    eprintln!(
        "log-canary: real runtime panic stdout-bytes=0 stderr-location-only-events=1 payload-absent"
    );
}

/// A running binary. Killed on drop, so a failed assertion leaks nothing.
#[derive(Debug)]
pub struct Process {
    child: Child,
    stdout_lines: Arc<Mutex<Vec<String>>>,
    stdout_reader: Option<JoinHandle<()>>,
    stderr_reader: Option<JoinHandle<Vec<u8>>>,
}

impl Process {
    /// Spawns the command and starts collecting its stdout lines.
    pub fn spawn(mut command: Command) -> Self {
        let mut child = command.spawn().expect("spawn binary");
        let stdout = child.stdout.take().expect("stdout is piped");
        let stdout_lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&stdout_lines);
        let stdout_reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                sink.lock().expect("log buffer").push(line);
            }
        });
        // The journal jobs write an event line to stderr for as long as the
        // process lives. A pipe nobody reads fills (16 KiB on macOS) and the
        // binary then blocks inside its own logging, shutdown included.
        let stderr_reader = child.stderr.take().map(|mut stderr| {
            thread::spawn(move || {
                let mut bytes = Vec::new();
                // A read error ends the capture; what was read is still returned.
                let _ = stderr.read_to_end(&mut bytes);
                bytes
            })
        });
        Self {
            child,
            stdout_lines,
            stdout_reader: Some(stdout_reader),
            stderr_reader,
        }
    }

    /// Waits for the `listening` log line of the named listener.
    pub fn listener_addr(&self, listener: &str) -> SocketAddr {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let found = self
                .stdout_lines
                .lock()
                .expect("log buffer")
                .iter()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|event| event["message"] == "listening" && event["listener"] == listener)
                .and_then(|event| event["local_addr"].as_str().map(str::to_owned));
            if let Some(addr) = found {
                return addr.parse().expect("local_addr is a socket address");
            }
            assert!(
                Instant::now() < deadline,
                "binary never logged its {listener} listener"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn terminate(&mut self) {
        let status = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .expect("run kill");
        assert!(status.success(), "kill -TERM failed");
    }

    pub fn wait(&mut self) -> ExitStatus {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status;
            }
            assert!(Instant::now() < deadline, "binary did not exit in time");
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Waits and asserts a zero exit. On failure the message carries the
    /// status and the end of both streams, so a CI log says why.
    pub fn assert_stopped_cleanly(&mut self, context: &str) {
        let status = self.wait();
        if !status.success() {
            let stdout = self.stdout();
            let stderr = self.stderr();
            panic!(
                "{context}: {status}\nstdout tail:\n{}\nstderr tail:\n{}",
                tail(&stdout),
                tail(&stderr)
            );
        }
    }

    /// Everything the binary printed to stdout. Call after `wait`.
    pub fn stdout(&mut self) -> String {
        if let Some(reader) = self.stdout_reader.take() {
            reader.join().expect("stdout reader");
        }
        self.stdout_lines.lock().expect("log buffer").join("\n")
    }

    /// Everything the binary printed to stderr. Call after `wait`.
    pub fn stderr(&mut self) -> String {
        let bytes = self
            .stderr_reader
            .take()
            .map(|reader| reader.join().expect("stderr reader"))
            .unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// The last lines of a captured stream, for failure messages.
fn tail(text: &str) -> String {
    const LINES: usize = 40;
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(LINES)..].join("\n")
}

/// `GET path` over plain HTTP/1.1; returns status and body.
pub fn get(addr: SocketAddr, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set timeout");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )
    .expect("send request");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    let status = response
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("status line");
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_owned())
        .unwrap_or_default();
    (status, body)
}

/// Starts `binary` with unreachable dependencies, checks its ops endpoints
/// report exactly `expected_checks` as failed, then stops it with SIGTERM.
pub fn assert_serves_ops_and_stops(
    binary: &str,
    extra_env: &[(&str, &str)],
    expected_checks: &[&str],
) {
    let mut command = command(binary);
    command.envs(UNREACHABLE_DEPENDENCIES.iter().copied());
    command.envs(extra_env.iter().copied());
    command.env("METRILARK__READINESS__PROBE_TIMEOUT_MS", "3000");
    let mut process = Process::spawn(command);
    let ops = process.listener_addr("ops");

    let (status, body) = get(ops, "/healthz");
    assert_eq!(status, 200, "{body}");

    let (status, body) = get(ops, "/readyz");
    assert_eq!(status, 503, "{body}");
    let report: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(report["ready"], false);
    let checks = report["checks"].as_object().expect("checks object");
    let mut names: Vec<_> = checks.keys().map(String::as_str).collect();
    names.sort_unstable();
    let mut expected = expected_checks.to_vec();
    expected.sort_unstable();
    assert_eq!(names, expected);
    for name in expected_checks {
        assert_eq!(checks[*name], "failed", "{name} in {body}");
    }

    process.terminate();
    process.assert_stopped_cleanly("graceful shutdown exits with 0");
}

/// What `binary` logs about a build with test hooks (ticket 1-11).
pub const TEST_HOOKS_MARKER: &str = "MLK_TEST_HOOKS_BUILD";

/// A build with `test-hooks` exits with `EX_CONFIG` before binding anything
/// when `METRILARK__ENV` is production or unset, and says why on stderr.
pub fn assert_refuses_production(binary: &str) {
    for env in [Some("production"), None] {
        assert_refuses_to_start(binary, env, &[], "test-hooks");
    }
}

/// Marker of a build with fake payment providers (`metrilark-core`).
pub const FAKE_PROVIDERS_MARKER: &str = "MLK_FAKE_PROVIDERS_BUILD";

/// Starts `binary` with `METRILARK__ENV` = `env` (removed when `None`) and
/// asserts it exits with EX_CONFIG before binding anything, naming `source`
/// on stderr. Returns stderr for further checks.
pub fn assert_refuses_to_start(
    binary: &str,
    env: Option<&str>,
    extra_env: &[(&str, &str)],
    source: &str,
) -> String {
    let mut command = command(binary);
    command
        .envs(UNREACHABLE_DEPENDENCIES.iter().copied())
        .envs(extra_env.iter().copied());
    match env {
        Some(env) => command.env("METRILARK__ENV", env),
        None => command.env_remove("METRILARK__ENV"),
    };
    let mut process = Process::spawn(command);
    assert_eq!(process.wait().code(), Some(EXIT_CONFIG), "env {env:?}");
    let stderr = process.stderr();
    assert!(
        stderr.contains(source),
        "stderr names {source} (env {env:?}): {stderr}"
    );
    let stdout = process.stdout();
    assert!(
        !stdout.contains("\"listening\""),
        "nothing was bound: {stdout}"
    );
    stderr
}

/// Starts `binary` in `env`, waits for its ops listener, stops it, and
/// returns everything it logged.
pub fn start_and_stop_in(binary: &str, env: &str, extra_env: &[(&str, &str)]) -> String {
    let mut command = command(binary);
    command
        .envs(UNREACHABLE_DEPENDENCIES.iter().copied())
        .envs(extra_env.iter().copied())
        .env("METRILARK__ENV", env);
    let mut process = Process::spawn(command);
    process.listener_addr("ops");
    process.terminate();
    process.assert_stopped_cleanly("binary stopped cleanly");
    process.stdout()
}

#[cfg(test)]
mod tests {
    use super::Process;
    use std::process::{Command, Stdio};

    /// More than any pipe buffer: a child whose stderr is not drained while it
    /// runs never reaches its exit.
    #[test]
    fn a_child_that_fills_stderr_still_exits() {
        const BYTES: usize = 200 * 1024;
        let mut command = Command::new("sh");
        command
            .args(["-c", &format!("head -c {BYTES} /dev/zero | tr '\\0' x >&2")])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut process = Process::spawn(command);
        assert!(process.wait().success());
        assert_eq!(process.stderr().len(), BYTES);
    }
}
