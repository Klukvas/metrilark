//! E4 fixture: the real `metrilark journal-guard` process, cluster reset and
//! durability_log / budget_snapshot access as the trusted fixture owner.
use crate::support::{Batch, Harness, Written, admin, await_sync_standby, env};
use metrilark_ingestion::journal_pg::{DurabilityBarrier, WriteFailure};
use sqlx::{PgPool, Row};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::Instant;

/// Which build of the CLI runs the guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Build {
    /// `--features test-hooks`: may read the scaled return/sampler bounds.
    Hooks,
    /// The plain debug build: product timings only.
    Plain,
}

/// Scaled bounds of a hooks build (entry 10 s and reaper 20 s never scale).
#[derive(Clone, Copy, Debug, Default)]
pub struct Scaled {
    pub return_streak_ms: Option<u64>,
    pub return_spacing_ms: Option<u64>,
    pub sampler_xact_ms: Option<u64>,
}

/// One JSON log line of the guard (stdout, catalog messages; 4-08 S5).
pub fn json(line: &str) -> serde_json::Value {
    serde_json::from_str(line).unwrap_or_else(|_| panic!("JSON log line: {line}"))
}

/// `key` of a logged line (`Null` when absent).
pub fn field(line: &str, key: &str) -> serde_json::Value {
    json(line)[key].clone()
}

/// The static exit line of a fatal refusal: `journal_guard_exit` at error
/// level with the refusal's code in `reason`.
pub fn is_exit_line(line: &str, code: &str) -> bool {
    let line = json(line);
    line["level"] == "ERROR" && line["code"] == "journal_guard_exit" && line["reason"] == code
}

pub struct Guard {
    child: Child,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Guard {
    /// `METRILARK__ENV=test`: required by a `test-hooks` build (G-26).
    pub async fn start(build: Build, port: u16, scaled: Scaled) -> Self {
        Self::start_in(build, port, scaled, "test").await
    }

    pub async fn start_in(build: Build, port: u16, scaled: Scaled, deploy_env: &str) -> Self {
        let binary = match build {
            Build::Hooks => env("METRILARK_E4_GUARD_BIN"),
            Build::Plain => env("METRILARK_E4_GUARD_PLAIN_BIN"),
        };
        let mut command = Command::new(binary);
        command
            .env_clear()
            .arg("journal-guard")
            .env("METRILARK__JOURNAL_GUARD_DB__HOST", "127.0.0.1")
            .env("METRILARK__JOURNAL_GUARD_DB__PORT", port.to_string())
            .env(
                "METRILARK__JOURNAL_GUARD_DB__DATABASE",
                env("METRILARK_E4_DATABASE"),
            )
            // Trust authentication in the fixture: the value is never used.
            .env("METRILARK__JOURNAL_GUARD_DB__PASSWORD", "throwaway-ci")
            // Guards on both nodes run at once: each takes a free port.
            .env("METRILARK__JOURNAL_GUARD__OPS_LISTEN_ADDR", "127.0.0.1:0")
            .env(
                "METRILARK__JOURNAL_GUARD__PGDATA_PATH",
                std::env::temp_dir(),
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        // An empty deploy_env leaves METRILARK__ENV unset.
        if !deploy_env.is_empty() {
            command.env("METRILARK__ENV", deploy_env);
        }
        for (name, value) in [
            (
                "METRILARK_TEST_GUARD_RETURN_STREAK_MS",
                scaled.return_streak_ms,
            ),
            (
                "METRILARK_TEST_GUARD_RETURN_SPACING_MS",
                scaled.return_spacing_ms,
            ),
            (
                "METRILARK_TEST_GUARD_SAMPLER_XACT_MS",
                scaled.sampler_xact_ms,
            ),
        ] {
            if let Some(value) = value {
                command.env(name, value.to_string());
            }
        }
        let mut child = command.spawn().expect("spawn metrilark journal-guard");
        let stdout = child.stdout.take().expect("stdout");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                sink.lock().expect("lines").push(line);
            }
        });
        Self { child, lines }
    }

    pub async fn on_primary(build: Build, scaled: Scaled) -> Self {
        let guard = Self::start(build, primary_port(), scaled).await;
        guard
            .await_event("journal_guard_reconciled", Duration::from_secs(20))
            .await;
        guard
    }

    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().expect("lines").clone()
    }

    pub fn events(&self, code: &str) -> Vec<String> {
        self.lines()
            .into_iter()
            .filter(|line| json(line)["code"] == code)
            .collect()
    }

    pub async fn await_event(&self, code: &str, within: Duration) -> String {
        let deadline = Instant::now() + within;
        loop {
            if let Some(line) = self.events(code).into_iter().next() {
                return line;
            }
            assert!(
                Instant::now() < deadline,
                "guard event {code} missing: {:?}",
                self.lines()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id().expect("running guard")
    }

    /// SIGTERM: the guard finishes its tick and exits 0.
    pub async fn stop(mut self) -> (ExitStatus, Vec<String>) {
        signal("-TERM", self.pid());
        let status = tokio::time::timeout(Duration::from_secs(20), self.child.wait())
            .await
            .expect("guard stops within 20 s")
            .expect("wait");
        tokio::time::sleep(Duration::from_millis(100)).await;
        (status, self.lines())
    }

    /// SIGKILL: a crash at an arbitrary point.
    pub async fn kill(mut self) {
        signal("-KILL", self.pid());
        self.child.wait().await.expect("wait");
    }

    /// The process ends on its own (fatal refusal).
    pub async fn exit(mut self, within: Duration) -> (ExitStatus, Vec<String>) {
        let status = tokio::time::timeout(within, self.child.wait())
            .await
            .expect("guard exits")
            .expect("wait");
        tokio::time::sleep(Duration::from_millis(100)).await;
        (status, self.lines())
    }

    pub async fn alive_after(&mut self, wait: Duration) -> bool {
        tokio::time::sleep(wait).await;
        self.child.try_wait().expect("try_wait").is_none()
    }
}

fn signal(name: &str, pid: u32) {
    let status = std::process::Command::new("kill")
        .args([name, &pid.to_string()])
        .status()
        .expect("kill");
    assert!(status.success(), "kill {name} {pid}");
}

pub fn primary_port() -> u16 {
    env("METRILARK_E4_PRIMARY_PORT").parse().expect("port")
}

/// Published port of the standby container (it changes after a restart).
pub fn standby_port() -> u16 {
    let output = std::process::Command::new("docker")
        .args(["port", &env("METRILARK_E3_STANDBY_CONTAINER"), "5432"])
        .output()
        .expect("docker port");
    let text = String::from_utf8(output.stdout).expect("UTF-8");
    let first = text.lines().next().expect("published standby port");
    first
        .rsplit(':')
        .next()
        .expect("port")
        .parse()
        .expect("port")
}

fn docker_quiet(args: &[&str]) {
    // Best effort: unpause fails when not paused, start is a no-op when running.
    let _ = std::process::Command::new("docker")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub async fn exec(admin: &PgPool, sql: &str) {
    crate::support::exec(admin, sql).await.expect("fixture SQL");
}

/// Every test starts healthy: standby streaming synchronously, parameter
/// `'journal_standby'`, flag `on`, no log/snapshot/heartbeat rows.
pub async fn reset() -> PgPool {
    let admin = admin().await;
    let standby = env("METRILARK_E3_STANDBY_CONTAINER");
    docker_quiet(&["unpause", &standby]);
    docker_quiet(&["start", &standby]);
    set_standby_names(&admin, "journal_standby").await;
    let database = env("METRILARK_E4_DATABASE");
    exec(
        &admin,
        &format!("ALTER DATABASE \"{database}\" SET journal.allow_degraded = 'on'"),
    )
    .await;
    exec(
        &admin,
        "DELETE FROM journal.durability_log; DELETE FROM journal.budget_snapshot; DELETE FROM journal.guard_disk",
    )
    .await;
    await_sync_standby(&admin).await;
    admin
}

pub async fn set_standby_names(admin: &PgPool, value: &str) {
    exec(
        admin,
        &format!("ALTER SYSTEM SET synchronous_standby_names = '{value}'"),
    )
    .await;
    exec(admin, "SELECT pg_reload_conf()").await;
    await_parameter(admin, value).await;
}

pub async fn parameter(admin: &PgPool) -> String {
    // A backend applies a reload before its next command: callers poll.
    let mut connection = admin.acquire().await.expect("admin");
    sqlx::query_scalar("SHOW synchronous_standby_names")
        .fetch_one(&mut *connection)
        .await
        .expect("show")
}

pub async fn await_parameter(admin: &PgPool, value: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while parameter(admin).await != value {
        assert!(
            Instant::now() < deadline,
            "parameter never became {value:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogRow {
    pub mode: String,
    pub from_lsn: Option<String>,
    pub to_lsn: Option<String>,
    pub caught_up_lsn: Option<String>,
}

pub async fn log_rows(admin: &PgPool) -> Vec<LogRow> {
    sqlx::query("SELECT mode, from_lsn::text, to_lsn::text, caught_up_lsn::text FROM journal.durability_log ORDER BY at")
        .fetch_all(admin)
        .await
        .expect("durability_log")
        .iter()
        .map(|row| LogRow {
            mode: row.get(0),
            from_lsn: row.get(1),
            to_lsn: row.get(2),
            caught_up_lsn: row.get(3),
        })
        .collect()
}

pub async fn await_log_len(admin: &PgPool, len: usize, within: Duration) -> Vec<LogRow> {
    let deadline = Instant::now() + within;
    loop {
        let rows = log_rows(admin).await;
        if rows.len() >= len {
            return rows;
        }
        assert!(Instant::now() < deadline, "durability_log rows: {rows:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Stub of budget_sampler (S6): the global row with `mode` and an age.
pub async fn publish(admin: &PgPool, mode: &str, age_seconds: i64) {
    sqlx::query("DELETE FROM journal.budget_snapshot WHERE scope = 'global'")
        .execute(admin)
        .await
        .expect("delete snapshot");
    sqlx::query("INSERT INTO journal.budget_snapshot (scope, unprocessed_bytes, organization_unprocessed_bytes, side_pool_bytes, organization_side_bytes, key_bytes, organization_key_bytes, free_bytes, mode, n_live, horizon_lag_ms, written_at) VALUES ('global', 0, 0, 0, 0, 0, 0, 0, $1, 1, 0, clock_timestamp() - $2 * interval '1 second')")
        .bind(mode)
        .bind(age_seconds)
        .execute(admin)
        .await
        .expect("publish snapshot");
}

/// A write whose caller allows the skip under a published degradation: the
/// product writer itself in the adapter rerun.
pub async fn write_skip(harness: &Harness, batch: &Batch) -> Written {
    if crate::support::adapter::enabled() {
        return crate::support::adapter::write(harness, batch, Instant::now()).await;
    }
    let mut request = batch.request(harness.origin, Instant::now());
    request.barrier = DurabilityBarrier::SkipIfPublishedDegraded;
    let resolver = batch.clone();
    harness
        .engine
        .write(request, move |input| Ok(resolver.resolve(input)))
        .await
}

pub fn failure(result: Written) -> metrilark_ingestion::journal_pg::EngineError {
    match result {
        Err(WriteFailure::Engine(error)) => error,
        Err(WriteFailure::Refused(())) => panic!("unexpected resolver refusal"),
        Ok(outcome) => panic!("unexpected ACK: {:?}", outcome.output),
    }
}

/// ingest_writer backends waiting for SyncRep.
pub async fn syncrep_waiters(admin: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE usename = 'ingest_writer' AND wait_event = 'SyncRep'")
        .fetch_one(admin)
        .await
        .expect("activity")
}
