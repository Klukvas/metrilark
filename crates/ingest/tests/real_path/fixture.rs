//! Real dependencies of the `ingest` binary: a migrated control-plane
//! PostgreSQL and a two-node journal. Nothing here writes the budget snapshot:
//! the binary's own sampler does, or every request is answered 503.
//! Tenants are created through the product storage API, so the plan, the
//! environments and the keys are the ones a customer would get.
use metrilark_control::{
    authz::{Rule, rule_for},
    plan::StubPlan,
};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::{RawToken, SessionDigest};
use metrilark_ingestion::journal_pg::{BudgetSnapshotReader, Observation};
use metrilark_storage::{
    auth::PgAuth,
    projects::{BackendKeyInput, PgProjects, ProjectInput},
};
use metrilark_testkit::Process;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{PgPool, Row as _};
use std::net::SocketAddr;
use std::str::FromStr;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

/// 1 TiB: the free-space estimate never reads as low on the fixture.
const VOLUME_BYTES: &str = "1099511627776";
const FIXTURE: &str = "run scripts/ci/ingest_real_path.py or scripts/ci/ingest_stack.py";

pub fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is required: {FIXTURE}"))
}

pub fn options(url: &str, role: &str) -> PgConnectOptions {
    PgConnectOptions::from_str(&url.replacen("postgres@", &format!("{role}@"), 1))
        .expect("fixture url")
        .ssl_mode(PgSslMode::Disable)
}

pub fn journal_options(role: &str) -> PgConnectOptions {
    options(&env("METRILARK_REAL_JOURNAL_URL"), role)
}

pub fn control_options(role: &str) -> PgConnectOptions {
    options(&env("METRILARK_REAL_CONTROL_URL"), role)
}

async fn pool(options: PgConnectOptions) -> PgPool {
    PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .expect("fixture pool")
}

pub async fn journal_admin() -> PgPool {
    pool(journal_options("postgres")).await
}

/// Waits until ingestion reads a fresh budget snapshot, as its own reader does.
pub async fn fresh_snapshot() {
    let mut reader = BudgetSnapshotReader::new(pool(journal_options("ingest_writer")).await);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let _ = reader.refresh().await;
        if matches!(reader.observe(Instant::now()), Observation::Fresh { .. }) {
            // The binary re-reads budgets at most every 2 s (`SNAPSHOT_REREAD`):
            // a refusal just before may have started its last read, and the next
            // request would still see the stale snapshot.
            tokio::time::sleep(Duration::from_millis(2_500)).await;
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the sampler of the binary never published a fresh budget snapshot"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn rule(name: &str) -> &'static Rule {
    rule_for(name).expect("authz matrix")
}

/// One organization on trial with a project, both environments and a backend
/// key in each, created the way the dashboard creates them.
pub struct Tenant {
    pub admin: PgPool,
    pub api: PgPool,
    pub user: Uuid,
    pub organization: Uuid,
    pub project: Uuid,
    pub environment: Uuid,
    pub staging_environment: Uuid,
    pub public_id: String,
    pub staging_public_id: String,
    pub backend_secret: String,
    pub staging_backend_secret: String,
    pub backend_key_id: Uuid,
    digest: SessionDigest,
}

impl Tenant {
    pub async fn new() -> Self {
        let admin = pool(control_options("postgres")).await;
        let api = pool(control_options("cp_api")).await;
        let digest = RawToken::generate().expect("entropy").session_digest();
        let user = user(&admin, &digest).await;
        let organization = organization(&admin, user).await;
        let projects = projects();
        let project = projects
            .create_project(
                &digest,
                rule("createProject"),
                organization,
                &ProjectInput {
                    name: "Real path".into(),
                    timezone: "UTC".into(),
                    domains: vec![],
                },
                &StubPlan,
            )
            .await
            .expect("project")
            .id;
        let environments = projects
            .list_environments(&digest, rule("listEnvironments"), organization, project)
            .await
            .expect("environments");
        let production = environments
            .iter()
            .find(|environment| environment.name == "production")
            .expect("production environment");
        let staging = environments
            .iter()
            .find(|environment| environment.name == "staging")
            .expect("staging environment");
        let backend = projects
            .create_backend_key(
                &digest,
                rule("createBackendKey"),
                organization,
                project,
                &BackendKeyInput {
                    environment: "production".into(),
                    name: "real-path".into(),
                    expires_at: None,
                },
            )
            .await
            .expect("backend key");
        let staging_backend = projects
            .create_backend_key(
                &digest,
                rule("createBackendKey"),
                organization,
                project,
                &BackendKeyInput {
                    environment: "staging".into(),
                    name: "real-path-staging".into(),
                    expires_at: None,
                },
            )
            .await
            .expect("staging backend key");
        let environment = sqlx::query_scalar(
            "SELECT id FROM public.environment WHERE project_id=$1 AND kind='production'",
        )
        .bind(project)
        .fetch_one(&admin)
        .await
        .expect("environment id");
        let staging_environment = sqlx::query_scalar(
            "SELECT id FROM public.environment WHERE project_id=$1 AND kind='staging'",
        )
        .bind(project)
        .fetch_one(&admin)
        .await
        .expect("staging environment id");
        Self {
            public_id: production.public_id.clone(),
            staging_public_id: staging.public_id.clone(),
            backend_secret: backend.secret,
            staging_backend_secret: staging_backend.secret,
            backend_key_id: backend.key.id,
            admin,
            api,
            user,
            organization,
            project,
            environment,
            staging_environment,
            digest,
        }
    }

    /// Ordinary user revocation through the control-plane product path
    /// (`revokeBackendKey`), not a direct SQL update.
    pub async fn revoke_production_backend_key(&self) {
        projects()
            .revoke_backend_key(
                &self.digest,
                rule("revokeBackendKey"),
                self.organization,
                self.project,
                self.backend_key_id,
            )
            .await
            .expect("revoke backend key");
    }

    /// The operator pause of 2-24: the three columns together.
    pub async fn pause(&self) {
        sqlx::query("UPDATE public.environment SET ingest_paused_at=now(), ingest_pause_reason='incident', paused_by=$2 WHERE id=$1")
            .bind(self.environment)
            .bind(self.user)
            .execute(&self.admin)
            .await
            .expect("pause");
    }

    /// The product deletion request; it suspends every key of the project.
    pub async fn request_deletion(&self) {
        sqlx::query("SELECT deletion_job_id FROM public.lifecycle_schedule('project',$1,$2)")
            .bind(self.project)
            .bind(self.user)
            .execute(&self.api)
            .await
            .expect("project deletion request");
    }

    pub async fn delete_property_keys(&self, keys: &[&str]) {
        let keys: Vec<String> = keys.iter().map(|key| (*key).to_owned()).collect();
        sqlx::query("SELECT deletion_job_id FROM public.property_keys_delete_request($1,$2,$3)")
            .bind(self.project)
            .bind(keys)
            .bind(self.user)
            .execute(&self.api)
            .await
            .expect("property deletion request");
    }
}

fn projects() -> PgProjects {
    let options = control_options("cp_api");
    let settings = PostgresSettings {
        host: options.get_host().to_owned(),
        port: options.get_port(),
        user: "cp_api".into(),
        database: options.get_database().expect("control database").to_owned(),
        max_connections: 4,
        acquire_timeout_ms: 5000,
        password: Some("fixture-only-unused-trust-password".into()),
        password_file: None,
    };
    PgAuth::new(&settings).expect("control plane").projects()
}

async fn user(admin: &PgPool, digest: &SessionDigest) -> Uuid {
    let email = format!("real-path-{}@example.test", Uuid::new_v4());
    let user = sqlx::query_scalar(
        "INSERT INTO public.user(email,email_canonical,name) VALUES ($1,$1,'Real path owner') RETURNING id",
    )
    .bind(email)
    .fetch_one(admin)
    .await
    .expect("user");
    sqlx::query("INSERT INTO public.auth_session(id_hash,user_id,idle_expires_at,absolute_expires_at,reauth_at,amr,device_label) VALUES ($1,$2,now()+interval '1 day',now()+interval '2 days',now(),ARRAY['password'],'Fixture')")
        .bind(digest.as_bytes().as_slice())
        .bind(user)
        .execute(admin)
        .await
        .expect("session");
    user
}

async fn organization(admin: &PgPool, user: Uuid) -> Uuid {
    let mut transaction = admin.begin().await.expect("transaction");
    let organization = sqlx::query_scalar(
        "INSERT INTO public.organization(name,created_by,trial_eligible) VALUES ('Real path org',$1,true) RETURNING id",
    )
    .bind(user)
    .fetch_one(&mut *transaction)
    .await
    .expect("organization");
    sqlx::query(
        "INSERT INTO public.membership(organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(organization)
    .bind(user)
    .execute(&mut *transaction)
    .await
    .expect("owner");
    transaction.commit().await.expect("organization commit");
    organization
}

/// The real `ingest` binary on the fixture databases, under the logins a
/// deployment gives it: `cp_ingest`, `ingest_writer` and, for its sampler,
/// `budget_sampler`.
pub struct Ingest {
    /// Killed on drop; held for the lifetime of the test.
    process: Process,
    key: std::path::PathBuf,
    pub addr: SocketAddr,
    pub ops: SocketAddr,
}

impl Drop for Ingest {
    fn drop(&mut self) {
        // The fixture key is the only file this test writes.
        let _ = std::fs::remove_file(&self.key);
    }
}

impl Ingest {
    /// `trusted_proxies`: the raw `METRILARK__INGEST__TRUSTED_PROXIES` value.
    /// Returns once the snapshot is fresh; no test seeds it.
    pub async fn start(trusted_proxies: Option<&str>) -> Self {
        Self::start_with_settings(trusted_proxies, &[]).await
    }

    pub async fn configured(settings: &[(&str, &str)]) -> Self {
        Self::start_with_settings(None, settings).await
    }

    async fn start_with_settings(trusted_proxies: Option<&str>, settings: &[(&str, &str)]) -> Self {
        let (mut command, key) = ingest_command(trusted_proxies);
        command.envs(settings.iter().copied());
        let process = Process::spawn(command);
        let addr = process.listener_addr("public");
        let ops = process.listener_addr("ops");
        let ingest = Self {
            process,
            key,
            addr,
            ops,
        };
        fresh_snapshot().await;
        ingest
    }

    /// `Process::drop` uses `Child::kill` (SIGKILL on Unix), then reaps it.
    pub fn kill(self) {
        drop(self);
    }

    pub fn wait(&mut self) -> (std::process::ExitStatus, String) {
        let status = self.process.wait();
        (status, self.process.stdout())
    }

    /// Value of the first `/metrics` sample whose line contains every part.
    pub fn metric(&self, parts: &[&str]) -> Option<f64> {
        let (status, body) = metrilark_testkit::get(self.ops, "/metrics");
        assert_eq!(status, 200, "{body}");
        body.lines()
            .filter(|line| !line.starts_with('#'))
            .find(|line| parts.iter().all(|part| line.contains(part)))
            .and_then(|line| line.rsplit(' ').next())
            .and_then(|value| value.parse().ok())
    }

    /// SIGTERM, then the journal task events of the binary. The process
    /// exits with 0 even when it gave up on a job after its drain timeout and
    /// aborted it, so the stop is clean only if it was also quick.
    pub fn stop(mut self) -> Vec<serde_json::Value> {
        let stopped = stop_cleanly(&mut self.process, "ingest");
        assert!(
            stopped
                .iter()
                .any(|event| event["code"] == "budget_sampler_stopping"),
            "the sampler closed its session itself: {stopped:?}"
        );
        stopped
    }
}

/// Wall time of one real-path scenario, including setup and teardown.
pub struct Scenario {
    name: &'static str,
    started: std::time::Instant,
}

impl Scenario {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            started: std::time::Instant::now(),
        }
    }
}

impl Drop for Scenario {
    fn drop(&mut self) {
        eprintln!(
            "real-path-time: {} {:.3} ms",
            self.name,
            self.started.elapsed().as_secs_f64() * 1000.0
        );
    }
}

/// Below the 8 s after which a service aborts the jobs that did not return.
const CLEAN_STOP: Duration = Duration::from_secs(6);

/// SIGTERM to `process`; panics unless it exits with 0 well inside the drain
/// timeout. Returns its journal task events ([`task_events`]).
pub fn stop_cleanly(process: &mut Process, binary: &str) -> Vec<serde_json::Value> {
    let started = std::time::Instant::now();
    process.terminate();
    let status = process.wait();
    let elapsed = started.elapsed();
    let (stdout, stderr) = (process.stdout(), process.stderr());
    let logs = format!("{stdout}\n{stderr}");
    assert!(status.success(), "{binary} stops with 0: {logs}");
    assert!(
        elapsed < CLEAN_STOP,
        "{binary} needed {elapsed:?} to stop: a job was still busy near the drain timeout\n{logs}"
    );
    // A session that had to be dropped instead of closed is only a warning.
    assert!(
        !logs.contains("forced_closed"),
        "{binary} dropped a session instead of closing it: {logs}"
    );
    task_events(&stdout, &stderr)
}

/// The journal task events of a binary: catalog lines on stdout whose code
/// names a sampler, runtime or cleanup event (4-08 S6), and the closed JSON
/// lines lifecycle events still write to stderr, its only output.
pub fn task_events(stdout: &str, stderr: &str) -> Vec<serde_json::Value> {
    let task_code = |event: &serde_json::Value| {
        event["code"].as_str().is_some_and(|code| {
            ["budget_sampler_", "journal_runtime_", "journal_cleanup_"]
                .iter()
                .any(|task| code.starts_with(task))
        })
    };
    let catalog = stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .filter(task_code);
    let lifecycle = stderr
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("event line: {line}")));
    catalog.chain(lifecycle).collect()
}

fn fingerprint_key() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "metrilark-real-path-key-{}-{}.bin",
        std::process::id(),
        Uuid::new_v4()
    ));
    std::fs::write(&path, [7u8; 32]).expect("fingerprint key");
    path
}

/// Rows of `journal.event` for one event id: the stored JSON payloads.
pub async fn journal_payloads(journal: &PgPool, event_id: &str) -> Vec<serde_json::Value> {
    sqlx::query("SELECT payload FROM journal.event WHERE event_id=$1 ORDER BY accepted_at")
        .bind(event_id)
        .fetch_all(journal)
        .await
        .expect("journal rows")
        .into_iter()
        .map(|row| {
            let payload: Vec<u8> = row.get(0);
            serde_json::from_slice(&payload).expect("payload JSON")
        })
        .collect()
}

/// Typed authorization fields of every `journal.event` row for one `event_id`.
/// Codes match the journal wire values: env_kind 1=production/2=staging,
/// source_class 1=public_browser/2=trusted_server, bill_class 1=billable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalTyped {
    pub environment_id: Uuid,
    pub env_kind: i16,
    pub source_class: i16,
    pub bill_class: i16,
    pub payload: serde_json::Value,
}

pub async fn journal_typed(journal: &PgPool, event_id: &str) -> Vec<JournalTyped> {
    sqlx::query(
        "SELECT environment_id, env_kind, source_class, bill_class, payload \
         FROM journal.event WHERE event_id=$1 \
         ORDER BY env_kind, source_class, accepted_at",
    )
    .bind(event_id)
    .fetch_all(journal)
    .await
    .expect("journal typed rows")
    .into_iter()
    .map(|row| {
        let payload: Vec<u8> = row.get(4);
        JournalTyped {
            environment_id: row.get(0),
            env_kind: row.get(1),
            source_class: row.get(2),
            bill_class: row.get(3),
            payload: serde_json::from_slice(&payload).expect("payload JSON"),
        }
    })
    .collect()
}

pub fn event_id(label: &str) -> String {
    format!("real-{label}-{}", Uuid::new_v4().simple())
}

/// Builds a real binary invocation without waiting for a listener.
pub fn ingest_command(
    trusted_proxies: Option<&str>,
) -> (std::process::Command, std::path::PathBuf) {
    let key = fingerprint_key();
    let journal = journal_options("ingest_writer");
    let sampler = journal_options("budget_sampler");
    let control = control_options("cp_ingest");
    let mut command = metrilark_testkit::command(env!("CARGO_BIN_EXE_ingest"));
    command
        // The analytics store stays unreachable: ingest never opens it.
        .envs(metrilark_testkit::UNREACHABLE_DEPENDENCIES.iter().copied())
        .env("METRILARK__INGEST__LISTEN_ADDR", "127.0.0.1:0")
        .env("METRILARK__INGEST__OPS_LISTEN_ADDR", "127.0.0.1:0")
        .env("METRILARK__INGEST__FINGERPRINT_KEY_FILE", &key)
        // Stable across the real_path suite: `quota_state_upsert` only inserts a
        // new `quota_mirror_flush` row when the instance already has one or the
        // rolling 7-day set is under 16 (product cap). A fresh UUID per
        // `Ingest::start` burns that cap across ~26 serial tests; one shared
        // instance_id is what a single binary would use, and tests that need a
        // distinct heartbeat override via `Ingest::configured`.
        .env(
            "METRILARK__JOURNAL_SAMPLER__INSTANCE_ID",
            "real-path-shared",
        )
        .env("METRILARK__JOURNAL_SAMPLER__VOLUME_BYTES", VOLUME_BYTES);
    for (section, options) in [
        ("JOURNAL_DB", &journal),
        ("JOURNAL_SAMPLER_DB", &sampler),
        ("CONTROL_DB", &control),
    ] {
        command
            .env(format!("METRILARK__{section}__HOST"), options.get_host())
            .env(
                format!("METRILARK__{section}__PORT"),
                options.get_port().to_string(),
            )
            .env(
                format!("METRILARK__{section}__USER"),
                options.get_username(),
            )
            .env(
                format!("METRILARK__{section}__DATABASE"),
                options.get_database().expect("database"),
            )
            .env(format!("METRILARK__{section}__PASSWORD"), "unused-trust");
    }
    if let Some(proxies) = trusted_proxies {
        command.env("METRILARK__INGEST__TRUSTED_PROXIES", proxies);
    }
    (command, key)
}
