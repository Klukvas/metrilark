//! E8 infrastructure acceptance (2-01 S8) against the dev compose project. Every test is `#[ignore]`
//! and runs only from `scripts/ci/journal_e8.py`, one at a time, in name order.
//! Each test checks the step file so a shuffled run fails instead of writing.
//! Killed writer clients see no COMMIT ACK; an exhausted writer pool uses the transient 503 class.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use metrilark_ingestion::journal_pg::{EngineError, Reason};
use sqlx::Executor;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

const STEP_FILE: &str = "/tmp/metrilark-e8-step";
/// What the writer role does inside a transaction that must wait for the standby.
/// Taking an xid alone leaves no WAL record before COMMIT, and PostgreSQL then
/// skips the synchronous wait: such a COMMIT returns at once with the standby gone.
const WRITER_RECORD: &str = "SELECT pg_catalog.pg_logical_emit_message(true, 'metrilark-e8', '')";

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("missing {name}"))
}

fn root() -> String {
    env("METRILARK_E8_ROOT")
}

fn compose(args: &[&str]) -> Output {
    let env_file = env("METRILARK_CI_ENV_FILE");
    let mut command = Command::new("docker");
    command
        .args([
            "compose",
            "--profile",
            "journal",
            "--env-file",
            &env_file,
            "-f",
            "docker-compose.dev.yml",
        ])
        .args(args)
        .current_dir(root())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
        .output()
        .unwrap_or_else(|error| panic!("docker compose: {error}"))
}

fn compose_ok(args: &[&str]) -> Output {
    let output = compose(args);
    assert!(
        output.status.success(),
        "compose {args:?} failed\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn service_id(service: &str) -> String {
    let running = text(&compose(&["ps", "-q", service]));
    if !running.is_empty() {
        return running;
    }
    text(&compose_ok(&["ps", "-aq", service]))
}

fn image_of(service: &str) -> String {
    let id = service_id(service);
    let output = Command::new("docker")
        .args(["inspect", "-f", "{{.Image}}", &id])
        .output()
        .expect("inspect image");
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn memory_of(service: &str) -> i64 {
    let id = service_id(service);
    let output = Command::new("docker")
        .args(["inspect", "-f", "{{.HostConfig.Memory}}", &id])
        .output()
        .expect("inspect memory");
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .expect("memory")
}

fn psql(service: &str, database: &str, user: &str, sql: &str) -> Output {
    let mut command = Command::new("docker");
    let env_file = env("METRILARK_CI_ENV_FILE");
    command
        .args([
            "compose",
            "--profile",
            "journal",
            "--env-file",
            &env_file,
            "-f",
            "docker-compose.dev.yml",
            "exec",
            "-T",
            service,
            "gosu",
            "postgres",
            "psql",
            "-X",
            "-q",
            "-A",
            "-t",
            "-h",
            "/var/run/postgresql",
            "-U",
            user,
            "-d",
            database,
            "-v",
            "ON_ERROR_STOP=1",
        ])
        .current_dir(root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("psql");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(sql.as_bytes())
        .expect("write sql");
    child.wait_with_output().expect("psql wait")
}

fn sql(service: &str, statement: &str) -> String {
    let user = env("METRILARK_DEV_JOURNAL_ADMIN_USER");
    let database = env("METRILARK__JOURNAL_DB__DATABASE");
    let output = psql(service, &database, &user, statement);
    assert!(
        output.status.success(),
        "sql on {service} failed: {statement}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    text(&output)
}

fn sql_status(service: &str, user: &str, statement: &str) -> Output {
    let database = env("METRILARK__JOURNAL_DB__DATABASE");
    psql(service, &database, user, statement)
}

/// For polls only: a node that has just been restarted refuses connections for a
/// moment (the socket is absent, then recovery is not consistent yet), and that
/// must be a retry. `sql` would end the test on the first refusal.
fn sql_if_up(service: &str, statement: &str) -> Option<String> {
    let output = sql_status(service, &env("METRILARK_DEV_JOURNAL_ADMIN_USER"), statement);
    output.status.success().then(|| text(&output))
}

fn setting(service: &str, name: &str) -> String {
    sql(
        service,
        &format!("SELECT setting FROM pg_catalog.pg_settings WHERE name = '{name}'"),
    )
}

fn unit(service: &str, name: &str) -> String {
    sql(
        service,
        &format!("SELECT coalesce(unit, '') FROM pg_catalog.pg_settings WHERE name = '{name}'"),
    )
}

async fn wait_until(label: &str, limit: Duration, mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while started.elapsed() < limit {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("{label} was not ready within {limit:?}");
}

fn streaming() -> bool {
    sql_if_up(
        "journal-pg-standby",
        "SELECT pg_catalog.pg_is_in_recovery() AND EXISTS (SELECT 1 FROM pg_catalog.pg_stat_wal_receiver WHERE status = 'streaming')",
    )
    .as_deref()
        == Some("t")
}

async fn wait_streaming() {
    wait_until("standby streaming", Duration::from_secs(90), streaming).await;
}

fn receipt_bytes() -> Vec<u8> {
    slot_bytes("bootstrap.receipt")
}

fn slot_bytes(name: &str) -> Vec<u8> {
    let path = format!("/slot_a/{name}");
    let output = compose_ok(&["exec", "-T", "journal-pg", "cat", &path]);
    output.stdout
}

fn marker_bytes() -> Vec<u8> {
    let output = compose(&[
        "exec",
        "-T",
        "journal-pg",
        "cat",
        "/slot_a/bootstrap.intent",
    ]);
    if output.status.success() {
        output.stdout
    } else {
        Vec::new()
    }
}

fn write_slot(name: &str, bytes: &[u8]) {
    let path = format!("/slot_a/{name}");
    let mut command = Command::new("docker");
    let env_file = env("METRILARK_CI_ENV_FILE");
    command
        .args([
            "compose",
            "--profile",
            "journal",
            "--env-file",
            &env_file,
            "-f",
            "docker-compose.dev.yml",
            "exec",
            "-T",
            "-u",
            "postgres",
            "journal-pg",
            "tee",
            &path,
        ])
        .current_dir(root())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("tee");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(bytes)
        .expect("write slot");
    let output = child.wait_with_output().expect("tee wait");
    assert!(
        output.status.success(),
        "write {name}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn remove_slot(name: &str) {
    compose_ok(&[
        "exec",
        "-T",
        "-u",
        "postgres",
        "journal-pg",
        "rm",
        "-f",
        &format!("/slot_a/{name}"),
    ]);
}

struct ReceiptFile {
    dataset: String,
    activation: String,
    incarnation: String,
    receipt_id: String,
    sha256_hex: String,
    body: String,
}

fn parse_receipt(bytes: &[u8]) -> ReceiptFile {
    let text = std::str::from_utf8(bytes).expect("receipt utf8");
    let mut lines = text.splitn(8, '\n');
    let format = lines.next().expect("format");
    assert_eq!(format, "MLJR1");
    let dataset = lines.next().expect("dataset").to_owned();
    let activation = lines.next().expect("activation").to_owned();
    let incarnation = lines.next().expect("incarnation").to_owned();
    let receipt_id = lines.next().expect("receipt").to_owned();
    let sha256_hex = lines.next().expect("sha").to_owned();
    let length: usize = lines.next().expect("len").parse().expect("length");
    let body = lines.next().expect("body");
    assert_eq!(body.len(), length, "receipt body length");
    ReceiptFile {
        dataset,
        activation,
        incarnation,
        receipt_id,
        sha256_hex,
        body: body.to_owned(),
    }
}

fn run_init(extra: &[&str]) -> Output {
    let mut args = vec!["run", "--rm", "--no-deps", "-T"];
    args.extend_from_slice(extra);
    args.push("journal-init");
    compose(&args)
}

fn expect_step(ready: &str, next: &str) {
    let current = fs::read_to_string(STEP_FILE).unwrap_or_default();
    assert_eq!(current.trim(), ready, "scenario order, wanted {ready}");
    fs::write(STEP_FILE, next).expect("step");
}

fn volume(service: &str, destination: &str) -> String {
    let id = service_id(service);
    let template = format!(
        "{{{{range .Mounts}}}}{{{{if eq .Destination \"{destination}\"}}}}{{{{.Name}}}}{{{{end}}}}{{{{end}}}}"
    );
    let output = Command::new("docker")
        .args(["inspect", "-f", &template, &id])
        .output()
        .expect("inspect mount");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    assert!(!name.is_empty(), "no volume for {destination}");
    name
}

fn bash_on_volume(volume_name: &str, mount: &str, script: &str) {
    let image = image_of("journal-pg");
    let spec = format!("{volume_name}:{mount}");
    let output = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--entrypoint",
            "bash",
            "-v",
            &spec,
            &image,
            "-c",
            script,
        ])
        .output()
        .expect("volume script");
    assert!(
        output.status.success(),
        "volume script failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn stop(services: &[&str]) {
    let mut args = vec!["stop"];
    args.extend_from_slice(services);
    compose_ok(&args);
}

fn start(services: &[&str]) {
    let mut args = vec!["start"];
    args.extend_from_slice(services);
    compose_ok(&args);
}

/// Everything the service's container has logged so far, restarts included,
/// as the two streams `compose logs` returns them. Each only grows, and they
/// are not interleaved, so a later part is cut from each one separately.
fn server_log(service: &str) -> (String, String) {
    let output = compose_ok(&["logs", "--no-color", "--no-log-prefix", service]);
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The stop reached the postmaster as a fast shutdown and the node came back
/// without crash recovery. `before` is `server_log` taken ahead of the restart.
fn assert_clean_restart(service: &str, before: &(String, String), started_clean: &str) {
    let now = server_log(service);
    let later = |all: &str, earlier: &str| -> String {
        all.get(earlier.len()..)
            .unwrap_or_else(|| panic!("{service}: the log shrank over a restart"))
            .to_owned()
    };
    let since = format!("{}{}", later(&now.0, &before.0), later(&now.1, &before.1));
    for expected in ["received fast shutdown request", started_clean] {
        assert!(
            since.contains(expected),
            "{service}: no `{expected}` after the restart:\n{since}"
        );
    }
    for crash in ["was interrupted", "not properly shut down"] {
        assert!(
            !since.contains(crash),
            "{service}: `{crash}` means the postmaster was killed:\n{since}"
        );
    }
}

fn terminate_sync_writers() {
    let _ = sql(
        "journal-pg",
        "SELECT pg_catalog.pg_terminate_backend(pid) FROM pg_catalog.pg_stat_activity WHERE usename = 'ingest_writer' AND pid <> pg_catalog.pg_backend_pid()",
    );
}

#[tokio::test]
#[ignore]
async fn a_replica_and_guard_are_ready() {
    expect_step("", "a");
    assert_eq!(
        memory_of("journal-pg"),
        3_221_225_472,
        "primary mem_limit 3 GiB"
    );
    assert_eq!(
        memory_of("journal-pg-standby"),
        1_073_741_824,
        "standby mem_limit 1 GiB"
    );
    assert_eq!(
        (
            setting("journal-pg", "shared_buffers"),
            unit("journal-pg", "shared_buffers")
        ),
        ("131072".into(), "8kB".into())
    );
    assert_eq!(
        (
            setting("journal-pg", "work_mem"),
            unit("journal-pg", "work_mem")
        ),
        ("4096".into(), "kB".into())
    );
    assert_eq!(
        (
            setting("journal-pg", "maintenance_work_mem"),
            unit("journal-pg", "maintenance_work_mem")
        ),
        ("262144".into(), "kB".into())
    );
    assert_eq!(setting("journal-pg", "max_connections"), "60");
    assert_eq!(setting("journal-pg", "max_locks_per_transaction"), "1024");
    assert_eq!(setting("journal-pg", "max_prepared_transactions"), "0");
    assert_eq!(setting("journal-pg", "hot_standby_feedback"), "off");
    assert_eq!(setting("journal-pg", "wal_level"), "replica");
    assert_eq!(
        (
            setting("journal-pg", "max_wal_size"),
            unit("journal-pg", "max_wal_size")
        ),
        ("2048".into(), "MB".into())
    );
    assert_eq!(
        (
            setting("journal-pg", "checkpoint_timeout"),
            unit("journal-pg", "checkpoint_timeout")
        ),
        ("900".into(), "s".into())
    );
    assert_eq!(setting("journal-pg", "archive_mode"), "off");
    assert_eq!(
        (
            setting("journal-pg", "max_slot_wal_keep_size"),
            unit("journal-pg", "max_slot_wal_keep_size")
        ),
        ("4096".into(), "MB".into())
    );
    assert_eq!(
        setting("journal-pg", "synchronous_standby_names"),
        "journal_standby"
    );
    assert_eq!(
        (
            setting("journal-pg-standby", "shared_buffers"),
            unit("journal-pg-standby", "shared_buffers")
        ),
        ("32768".into(), "8kB".into())
    );
    assert_eq!(setting("journal-pg-standby", "hot_standby_feedback"), "off");
    assert!(streaming(), "standby is not streaming");
    assert_eq!(service_id("journal-guard").lines().count(), 1);
    assert_eq!(service_id("journal-guard-standby").lines().count(), 1);
    assert_eq!(
        sql(
            "journal-pg",
            "SELECT count(*) FROM pg_catalog.pg_replication_slots WHERE slot_name = 'journal_standby' AND slot_type = 'physical'"
        ),
        "1"
    );
}

#[tokio::test]
#[ignore]
async fn b_clean_init_receipt_matches_meta_and_h() {
    expect_step("a", "b");
    let file = parse_receipt(&receipt_bytes());
    let meta = sql(
        "journal-pg",
        "SELECT epoch::text || ' ' || phase || ' ' || active_slot || ' ' || dataset_id::text || ' ' || activation_id::text || ' ' || incarnation::text FROM journal.journal_meta",
    );
    assert_eq!(
        meta,
        format!(
            "1 active slot_a {} {} {}",
            file.dataset, file.activation, file.incarnation
        )
    );
    let row = sql(
        "journal-pg",
        "SELECT receipt_id::text || ' ' || encode(receipt_sha256, 'hex') || ' ' || receipt_body::text FROM journal.dataset_bootstrap_receipt",
    );
    assert_eq!(
        row,
        format!("{} {} {}", file.receipt_id, file.sha256_hex, file.body)
    );
    let highwater = sql(
        "journal-pg",
        "SELECT exposure_state || ' ' || cycle_id::text || ' ' || encode(exposure_continuity_sha256, 'hex') FROM journal.processing_highwater",
    );
    assert_eq!(
        highwater,
        format!("known_clear {} {}", file.receipt_id, file.sha256_hex)
    );
    assert_eq!(marker_bytes(), b"journal-init-intent\n");
}

#[tokio::test]
#[ignore]
async fn c_repeat_init_is_already_initialized() {
    expect_step("b", "c");
    let before = receipt_bytes();
    let output = run_init(&[]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(text(&output), "already_initialized");
    assert_eq!(receipt_bytes(), before);
}

#[tokio::test]
#[ignore]
async fn d_restart_keeps_one_guard_and_the_receipt() {
    expect_step("c", "d");
    let before = receipt_bytes();
    let primary_log = server_log("journal-pg");
    compose_ok(&["restart", "journal-pg"]);
    wait_until("primary", Duration::from_secs(60), || {
        sql_if_up("journal-pg", "SELECT 1").as_deref() == Some("1")
    })
    .await;
    // The guard keeps a session open: a smart shutdown would wait for it.
    assert_clean_restart(
        "journal-pg",
        &primary_log,
        "database system was shut down at",
    );
    let standby_log = server_log("journal-pg-standby");
    compose_ok(&[
        "restart",
        "journal-pg-standby",
        "journal-guard",
        "journal-guard-standby",
    ]);
    wait_streaming().await;
    assert_clean_restart(
        "journal-pg-standby",
        &standby_log,
        "database system was shut down in recovery at",
    );
    assert_eq!(service_id("journal-guard").lines().count(), 1);
    assert_eq!(service_id("journal-guard-standby").lines().count(), 1);
    let output = run_init(&[]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(text(&output), "already_initialized");
    assert_eq!(receipt_bytes(), before);
    assert_eq!(
        sql("journal-pg", "SELECT count(*) FROM journal.journal_meta"),
        "1"
    );
}

#[tokio::test]
#[ignore]
async fn e_migration_identity_over_the_network_is_refused() {
    expect_step("d", "e");
    let id = service_id("journal-pg");
    let image = image_of("journal-pg");
    let user = env("METRILARK_DEV_JOURNAL_ADMIN_USER");
    let database = env("METRILARK__JOURNAL_DB__DATABASE");
    let network = format!("container:{id}");
    let output = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--network",
            &network,
            "--entrypoint",
            "psql",
            &image,
            "-h",
            "127.0.0.1",
            "-U",
            &user,
            "-d",
            &database,
            "-c",
            "SELECT 1",
        ])
        .output()
        .expect("tcp psql");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "TCP superuser was accepted: {stderr}"
    );
    assert!(
        stderr.contains("pg_hba.conf") || stderr.contains("reject"),
        "unexpected refusal: {stderr}"
    );
    assert_eq!(sql("journal-pg", "SELECT current_user"), user);
}

#[tokio::test]
#[ignore]
async fn f_guard_password_file_and_sampler_auth() {
    expect_step("e", "f");
    for service in ["journal-guard", "journal-guard-standby"] {
        let file = compose_ok(&["exec", "-T", service, "cat", "/tmp/journal-guard.password"]);
        assert_eq!(text(&file), "trust-unused");
        let path = compose_ok(&[
            "exec",
            "-T",
            service,
            "printenv",
            "METRILARK__JOURNAL_GUARD_DB__PASSWORD_FILE",
        ]);
        assert_eq!(text(&path), "/tmp/journal-guard.password");
        let pgdata = compose_ok(&[
            "exec",
            "-T",
            service,
            "printenv",
            "METRILARK__JOURNAL_GUARD__PGDATA_PATH",
        ]);
        assert_eq!(text(&pgdata), "/var/lib/postgresql");
        assert_eq!(service_id(service).lines().count(), 1);
    }
    let sampler = service_id_any("journal-sampler-auth");
    let exit = Command::new("docker")
        .args(["inspect", "-f", "{{.State.ExitCode}}", &sampler])
        .output()
        .expect("sampler inspect");
    assert_eq!(String::from_utf8_lossy(&exit.stdout).trim(), "0");
    let env_dump = Command::new("docker")
        .args([
            "inspect",
            "-f",
            "{{range .Config.Env}}{{println .}}{{end}}",
            &sampler,
        ])
        .output()
        .expect("sampler env");
    let env_text = String::from_utf8_lossy(&env_dump.stdout);
    assert!(env_text.contains("METRILARK__JOURNAL_SAMPLER__VOLUME_BYTES=42949672960"));
    assert!(env_text.contains("METRILARK__JOURNAL_SAMPLER__INSTANCE_ID=dev-journal-1"));
    assert!(
        env_text
            .contains("METRILARK__JOURNAL_SAMPLER_DB__PASSWORD_FILE=/tmp/journal-sampler.password")
    );
    let login = sql_status(
        "journal-pg",
        "budget_sampler",
        "SELECT current_user || ' ' || current_setting('synchronous_commit')",
    );
    assert!(
        login.status.success(),
        "{}",
        String::from_utf8_lossy(&login.stderr)
    );
    assert_eq!(text(&login), "budget_sampler local");
}

fn service_id_any(service: &str) -> String {
    let output = compose_ok(&["ps", "-aq", service]);
    let id = text(&output);
    assert!(
        !id.is_empty() && !id.contains('\n'),
        "expected one {service}"
    );
    id
}

#[tokio::test]
#[ignore]
async fn g_killed_writer_client_sees_no_commit_ack() {
    expect_step("f", "g");
    // Guards first: a live guard clears the standby name 10 s after the
    // replica is gone, and the killed COMMIT would then succeed.
    stop(&["journal-guard", "journal-guard-standby"]);
    stop(&["journal-pg-standby"]);
    let id = service_id("journal-pg");
    let image = image_of("journal-pg");
    let database = env("METRILARK__JOURNAL_DB__DATABASE");
    let name = format!("metrilark-e8-kill-{}", std::process::id());
    let transaction = format!("BEGIN; {WRITER_RECORD}; COMMIT;");
    let _ = Command::new("docker").args(["rm", "-f", &name]).output();
    let network = format!("container:{id}");
    let mut child = Command::new("docker")
        .args([
            "run",
            "--name",
            &name,
            "--network",
            &network,
            "--entrypoint",
            "psql",
            &image,
            "-h",
            "127.0.0.1",
            "-U",
            "ingest_writer",
            "-d",
            &database,
            "-v",
            "ON_ERROR_STOP=1",
            "-c",
            &transaction,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("kill client");
    wait_until("SyncRep", Duration::from_secs(8), || {
        sql(
            "journal-pg",
            "SELECT count(*) FROM pg_catalog.pg_stat_activity WHERE usename = 'ingest_writer' AND wait_event = 'SyncRep'",
        ) == "1"
    })
    .await;
    let killed = Command::new("docker")
        .args(["kill", &name])
        .output()
        .expect("docker kill");
    assert!(
        killed.status.success(),
        "{}",
        String::from_utf8_lossy(&killed.stderr)
    );
    let finished = child.wait().expect("client wait");
    assert!(
        !finished.success(),
        "the client observed a completed response"
    );
    let inspected = Command::new("docker")
        .args(["inspect", "-f", "{{.State.ExitCode}}", &name])
        .output()
        .expect("inspect client");
    assert_ne!(String::from_utf8_lossy(&inspected.stdout).trim(), "0");
    terminate_sync_writers();
    let _ = Command::new("docker").args(["rm", "-f", &name]).output();
    restore_synchronous().await;
}

/// One session of the writer role over the published port, as ingestion opens it.
async fn writer_pool() -> sqlx::PgPool {
    let port: u16 = env("METRILARK__JOURNAL_DB__PORT").parse().expect("port");
    let options = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(port)
        .username("ingest_writer")
        .database(&env("METRILARK__JOURNAL_DB__DATABASE"));
    PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(2))
        .connect_with(options)
        .await
        .expect("pool")
}

#[tokio::test]
#[ignore]
async fn h_exhausted_writer_pool_is_the_transient_503_class() {
    expect_step("g", "h");
    stop(&["journal-guard", "journal-guard-standby"]);
    stop(&["journal-pg-standby"]);
    let pool = writer_pool().await;
    let mut hold = pool.acquire().await.expect("the one connection");
    hold.execute("BEGIN").await.expect("begin");
    hold.execute(WRITER_RECORD).await.expect("writer record");
    let waiting = tokio::spawn(async move {
        let _ = hold.execute("COMMIT").await;
    });
    wait_until("pool holder in SyncRep", Duration::from_secs(8), || {
        sql(
            "journal-pg",
            "SELECT count(*) FROM pg_catalog.pg_stat_activity WHERE usename = 'ingest_writer' AND wait_event = 'SyncRep'",
        ) == "1"
    })
    .await;
    let error = pool
        .acquire()
        .await
        .expect_err("the only connection is busy");
    let classified = EngineError::classify_connect(&error);
    assert!(
        matches!(classified, EngineError::PoolExhausted),
        "{classified:?}"
    );
    let disposition = classified.disposition();
    assert_eq!(disposition.reason, Reason::PoolExhausted);
    assert_eq!(
        disposition.reason.class().base_seconds(),
        5,
        "503 transient class"
    );
    waiting.abort();
    terminate_sync_writers();
    restore_synchronous().await;
}

async fn restore_synchronous() {
    start(&["journal-pg-standby"]);
    wait_streaming().await;
    start(&["journal-guard", "journal-guard-standby"]);
    wait_until("synchronous standby", Duration::from_secs(40), || {
        setting("journal-pg", "synchronous_standby_names") == "journal_standby" && streaming()
    })
    .await;
}

#[tokio::test]
#[ignore]
async fn i_degradation_and_return() {
    expect_step("h", "i");
    stop(&["journal-pg-standby"]);
    wait_until("degraded", Duration::from_secs(40), || {
        setting("journal-pg", "synchronous_standby_names").is_empty()
            && sql(
                "journal-pg",
                "SELECT mode FROM journal.durability_log ORDER BY at DESC LIMIT 1",
            ) == "degraded"
    })
    .await;
    // The session is opened first: the limit is for the COMMIT, not for starting a client.
    let pool = writer_pool().await;
    let mut writer = pool.acquire().await.expect("writer session");
    let started = Instant::now();
    for statement in ["BEGIN", WRITER_RECORD, "COMMIT"] {
        writer.execute(statement).await.expect(statement);
    }
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "degraded commit waited"
    );
    start(&["journal-pg-standby"]);
    wait_until("returned", Duration::from_secs(90), || {
        setting("journal-pg", "synchronous_standby_names") == "journal_standby"
            && sql(
                "journal-pg",
                "SELECT mode FROM journal.durability_log ORDER BY at DESC LIMIT 1",
            ) == "synchronous"
            && streaming()
    })
    .await;
}

#[tokio::test]
#[ignore]
async fn j_lost_host_record_is_not_recreated() {
    expect_step("i", "j");
    let receipt = receipt_bytes();
    let marker = marker_bytes();
    let dataset = sql(
        "journal-pg",
        "SELECT dataset_id::text FROM journal.journal_meta",
    );
    remove_slot("bootstrap.receipt");
    remove_slot("bootstrap.intent");
    let output = run_init(&[]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(text(&output), "refused:host_record_lost");
    assert_eq!(
        sql(
            "journal-pg",
            "SELECT dataset_id::text FROM journal.journal_meta"
        ),
        dataset
    );
    assert_eq!(
        sql(
            "journal-pg",
            "SELECT count(*) FROM journal.dataset_bootstrap_receipt"
        ),
        "1"
    );
    let still_gone = compose(&[
        "exec",
        "-T",
        "journal-pg",
        "cat",
        "/slot_a/bootstrap.receipt",
    ]);
    assert!(!still_gone.status.success(), "init recreated the receipt");
    write_slot("bootstrap.receipt", &receipt);
    write_slot("bootstrap.intent", &marker);
}

#[tokio::test]
#[ignore]
async fn k_standby_call_is_refused() {
    expect_step("j", "k");
    let before = compose_ok(&[
        "exec",
        "-T",
        "journal-pg",
        "sha256sum",
        "/slot_a/bootstrap.receipt",
    ]);
    let user = env("METRILARK_DEV_JOURNAL_ADMIN_USER");
    let database = env("METRILARK__JOURNAL_DB__DATABASE");
    let output = compose(&[
        "exec",
        "-T",
        "-e",
        "METRILARK_JOURNAL_INIT_SOCKET=/var/run/postgresql",
        "-e",
        &format!("METRILARK_JOURNAL_INIT_USER={user}"),
        "-e",
        &format!("METRILARK_JOURNAL_INIT_DATABASE={database}"),
        "-e",
        "METRILARK_JOURNAL_INIT_SLOT=/slot_a",
        "journal-pg-standby",
        "/usr/local/bin/metrilark-journal-init",
    ]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(text(&output), "refused:standby");
    let sql_call = sql_status(
        "journal-pg-standby",
        &user,
        "SELECT * FROM journal.bootstrap_dataset()",
    );
    assert!(!sql_call.status.success());
    let stderr = String::from_utf8_lossy(&sql_call.stderr);
    assert!(stderr.contains("server is in recovery"), "{stderr}");
    let after = compose_ok(&[
        "exec",
        "-T",
        "journal-pg",
        "sha256sum",
        "/slot_a/bootstrap.receipt",
    ]);
    assert_eq!(text(&before), text(&after));
}

#[tokio::test]
#[ignore]
async fn l_not_empty_is_refused() {
    expect_step("k", "l");
    stop(&["journal-guard", "journal-guard-standby"]);
    let dataset = sql(
        "journal-pg",
        "SELECT dataset_id::text FROM journal.journal_meta",
    );
    sql(
        "journal-pg",
        "CREATE TABLE public.e8_meta AS TABLE journal.journal_meta; DELETE FROM journal.journal_meta",
    );
    let receipt = receipt_bytes();
    let host = slot_bytes("host.record");
    remove_slot("bootstrap.receipt");
    remove_slot("bootstrap.intent");
    // 4-07 S13: the slot's host record alone refuses before the SQL call.
    let present = run_init(&[]);
    assert_eq!(
        present.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&present.stderr)
    );
    assert_eq!(text(&present), "refused:host_record_present");
    remove_slot("host.record");
    let output = run_init(&[]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(text(&output), "refused:not_empty");
    assert_eq!(
        sql(
            "journal-pg",
            "SELECT dataset_id::text FROM journal.dataset_bootstrap_receipt"
        ),
        dataset,
        "not_empty must not mint another dataset"
    );
    sql(
        "journal-pg",
        "INSERT INTO journal.journal_meta SELECT * FROM public.e8_meta; DROP TABLE public.e8_meta",
    );
    write_slot("bootstrap.receipt", &receipt);
    write_slot("host.record", &host);
    remove_slot("bootstrap.intent");
    let again = run_init(&[]);
    assert!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    assert_eq!(text(&again), "already_initialized");
    start(&["journal-guard", "journal-guard-standby"]);
}

#[tokio::test]
#[ignore]
async fn m_lost_pgdata_with_the_receipt_is_refused() {
    expect_step("l", "m");
    let receipt = receipt_bytes();
    let data = volume("journal-pg", "/var/lib/postgresql");
    stop(&[
        "journal-guard",
        "journal-guard-standby",
        "journal-pg-standby",
        "journal-pg",
    ]);
    let archive = archive_volume(&data);
    bash_on_volume(&data, "/var/lib/postgresql", "rm -rf /var/lib/postgresql/*");
    start(&["journal-pg"]);
    wait_until("fresh primary", Duration::from_secs(60), || {
        compose(&[
            "exec",
            "-T",
            "journal-pg",
            "test",
            "-f",
            "/var/lib/postgresql/READY",
        ])
        .status
        .success()
    })
    .await;
    let output = run_init(&[]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(text(&output), "refused:receipt_present");
    let kept = compose_ok(&[
        "exec",
        "-T",
        "journal-pg",
        "cat",
        "/slot_a/bootstrap.receipt",
    ]);
    assert_eq!(
        kept.stdout, receipt,
        "lost PGDATA must not rewrite the receipt"
    );
    stop(&["journal-pg"]);
    restore_volume(&data, &archive);
    let _ = fs::remove_file(&archive);
    start(&[
        "journal-pg",
        "journal-pg-standby",
        "journal-guard",
        "journal-guard-standby",
    ]);
    wait_streaming().await;
}

fn archive_volume(volume_name: &str) -> std::path::PathBuf {
    let archive = std::path::PathBuf::from("/tmp/metrilark-e8-pgdata.tar");
    let image = image_of("journal-pg");
    let spec = format!("{volume_name}:/var/lib/postgresql");
    let host = format!("{}:/backup", archive.parent().expect("parent").display());
    let output = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--entrypoint",
            "tar",
            "-v",
            &spec,
            "-v",
            &host,
            &image,
            "-C",
            "/var/lib/postgresql",
            "-cf",
            "/backup/metrilark-e8-pgdata.tar",
            ".",
        ])
        .output()
        .expect("archive");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    archive
}

fn restore_volume(volume_name: &str, archive: &Path) {
    let image = image_of("journal-pg");
    let spec = format!("{volume_name}:/var/lib/postgresql");
    let host = format!("{}:/backup:ro", archive.parent().expect("parent").display());
    let output = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--entrypoint",
            "bash",
            "-v",
            &spec,
            "-v",
            &host,
            &image,
            "-c",
            "rm -rf /var/lib/postgresql/* && tar -C /var/lib/postgresql -xf /backup/metrilark-e8-pgdata.tar",
        ])
        .output()
        .expect("restore");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore]
async fn n_commit_without_the_file_is_recovered() {
    expect_step("m", "n");
    stop(&[
        "journal-guard",
        "journal-guard-standby",
        "journal-pg-standby",
        "journal-pg",
    ]);
    let data = volume_stopped("journal-pg", "/var/lib/postgresql");
    let slot = volume_stopped("journal-pg", "/slot_a");
    bash_on_volume(&data, "/var/lib/postgresql", "rm -rf /var/lib/postgresql/*");
    bash_on_volume(&slot, "/slot_a", "rm -rf /slot_a/*");
    start(&["journal-pg"]);
    wait_until("wiped primary", Duration::from_secs(60), || {
        compose(&[
            "exec",
            "-T",
            "journal-pg",
            "test",
            "-f",
            "/var/lib/postgresql/READY",
        ])
        .status
        .success()
    })
    .await;
    let migrated = compose(&["run", "--rm", "--no-deps", "-T", "journal-migrate"]);
    assert!(
        migrated.status.success(),
        "{}",
        String::from_utf8_lossy(&migrated.stderr)
    );
    let failed = run_init(&["-e", "METRILARK_TEST_JOURNAL_INIT_FAIL=after_commit"]);
    assert_eq!(
        failed.status.code(),
        Some(75),
        "{}\n{}",
        text(&failed),
        String::from_utf8_lossy(&failed.stderr)
    );
    assert_eq!(text(&failed), "failed:after_commit");
    assert_eq!(marker_bytes(), b"journal-init-intent\n");
    let missing = compose(&[
        "exec",
        "-T",
        "journal-pg",
        "test",
        "!",
        "-e",
        "/slot_a/bootstrap.receipt",
    ]);
    assert!(
        missing.status.success(),
        "receipt file exists before recovery"
    );
    let stored = sql(
        "journal-pg",
        "SELECT encode(sha256(convert_to(receipt_body::text, 'UTF8')), 'hex') || ' ' || receipt_body::text FROM journal.dataset_bootstrap_receipt",
    );
    let recovered = run_init(&[]);
    assert!(
        recovered.status.success(),
        "{}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert_eq!(text(&recovered), "recovered");
    let file = parse_receipt(&receipt_bytes());
    let mut parts = stored.splitn(2, ' ');
    let digest = parts.next().expect("digest");
    let body = parts.next().expect("body");
    assert_eq!(file.sha256_hex, digest);
    assert_eq!(file.body, body);
    assert_eq!(
        sql(
            "journal-pg",
            "SELECT phase || ' ' || epoch::text FROM journal.journal_meta"
        ),
        "active 1"
    );
}

fn volume_stopped(service: &str, destination: &str) -> String {
    let output = compose_ok(&["ps", "-aq", service]);
    let id = text(&output);
    let template = format!(
        "{{{{range .Mounts}}}}{{{{if eq .Destination \"{destination}\"}}}}{{{{.Name}}}}{{{{end}}}}{{{{end}}}}"
    );
    let inspected = Command::new("docker")
        .args(["inspect", "-f", &template, &id])
        .output()
        .expect("inspect stopped mount");
    assert!(
        inspected.status.success(),
        "{}",
        String::from_utf8_lossy(&inspected.stderr)
    );
    let name = String::from_utf8_lossy(&inspected.stdout).trim().to_owned();
    assert!(!name.is_empty(), "no volume {destination}");
    name
}
