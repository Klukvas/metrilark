//! Shared E5 fixture access: pools, the docker-exec adapter of the native
//! actor (the actor runs inside each PostgreSQL container under `postgres`),
//! gates and catalog/file probes; fixture pairs of past hours live in
//! `pairs` and are re-exported here. Values are synthetic; no PII is involved.
use chrono::{DateTime, Duration as Span, Utc};
use metrilark_ingestion::journal_lifecycle::{
    ACTOR_PROGRAM, ActorFuture, ActorOutput, HookFn, HookPoint, Hooks, Lifecycle, LifecycleEvent,
    LifecyclePools, LifecycleTimings, Node, PARENTS, ReadbackActor, RoundOutcome, TickReport,
    floor_hour,
};
use metrilark_ingestion::journal_readback::ActorPhase;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{PgPool, Row};
use std::str::FromStr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, Semaphore};
use uuid::Uuid;

pub use crate::pairs::{
    Pair, anchor_now, create_leaf, insert_rows, lookback_pair, old_pair, pair, pair_hour, pair_with,
};

pub fn env(name: &str) -> String {
    std::env::var(name)
        .unwrap_or_else(|_| panic!("{name} is required: run scripts/ci/journal_e5.py"))
}

pub async fn pool(var: &str, connections: u32) -> PgPool {
    let options = PgConnectOptions::from_str(&env(var))
        .expect("url")
        .ssl_mode(PgSslMode::Disable);
    PgPoolOptions::new()
        .max_connections(connections)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options)
        .await
        .unwrap_or_else(|error| panic!("{var}: {error}"))
}

pub async fn admin() -> PgPool {
    pool("METRILARK_E5_ADMIN_URL", 4).await
}

pub async fn standby_admin() -> PgPool {
    pool("METRILARK_E5_STANDBY_ADMIN_URL", 2).await
}

pub async fn maint() -> PgPool {
    pool("METRILARK_E5_MAINT_URL", 2).await
}

pub async fn lifecycle_pools() -> LifecyclePools {
    LifecyclePools {
        primary: pool("METRILARK_E5_MAINT_URL", 1).await,
        detach: pool("METRILARK_E5_MAINT_URL", 1).await,
        standby: pool("METRILARK_E5_STANDBY_MAINT_URL", 1).await,
    }
}

pub fn primary_container() -> String {
    env("METRILARK_E5_PRIMARY_CONTAINER")
}

pub fn standby_container() -> String {
    env("METRILARK_E5_STANDBY_CONTAINER")
}

/// The E5 adapter: `docker exec -u postgres <node> <fixed program> <op> <phase>`.
/// Production elevation/transport is S8/4-08; the actor itself checks the euid.
pub struct DockerActor {
    pub user: &'static str,
}

impl ReadbackActor for DockerActor {
    fn run(
        &self,
        node: Node,
        operation_id: Uuid,
        phase: ActorPhase,
        timeout: Duration,
    ) -> ActorFuture<'_> {
        let container = match node {
            Node::Primary => primary_container(),
            Node::Standby => standby_container(),
        };
        let user = self.user;
        Box::pin(async move {
            let child = tokio::process::Command::new("docker")
                .args([
                    "exec",
                    "-u",
                    user,
                    &container,
                    ACTOR_PROGRAM,
                    &operation_id.to_string(),
                    phase.as_str(),
                ])
                .kill_on_drop(true)
                .output();
            let output = tokio::time::timeout(timeout, child)
                .await
                .map_err(|_| "actor_timeout")?
                .map_err(|_| "actor_spawn")?;
            Ok(ActorOutput {
                exit_code: output.status.code().unwrap_or(-1),
                stdout: output.stdout,
            })
        })
    }
}

/// An adapter that always fails (actor not reachable on the node).
pub struct DeadActor;

impl ReadbackActor for DeadActor {
    fn run(
        &self,
        _node: Node,
        _operation_id: Uuid,
        _phase: ActorPhase,
        _timeout: Duration,
    ) -> ActorFuture<'_> {
        Box::pin(async {
            Ok(ActorOutput {
                exit_code: 5,
                stdout: Vec::new(),
            })
        })
    }
}

/// An adapter whose receipt conflicts with the stored one: a wrong answer,
/// which stays an admission-closing incident on the standby (Q2, 4-07 S19).
pub struct ConflictingActor;

impl ReadbackActor for ConflictingActor {
    fn run(
        &self,
        _node: Node,
        _operation_id: Uuid,
        _phase: ActorPhase,
        _timeout: Duration,
    ) -> ActorFuture<'_> {
        Box::pin(async {
            Ok(ActorOutput {
                exit_code: 6,
                stdout: Vec::new(),
            })
        })
    }
}

/// The real standby actor, except for one operation (when set), which fails
/// with an error of that operation alone.
pub struct FailingFor {
    pub inner: DockerActor,
    pub operation_id: Arc<Mutex<Option<Uuid>>>,
    pub code: &'static str,
}

impl ReadbackActor for FailingFor {
    fn run(
        &self,
        node: Node,
        operation_id: Uuid,
        phase: ActorPhase,
        timeout: Duration,
    ) -> ActorFuture<'_> {
        let failing = *self.operation_id.lock().expect("failing operation");
        if failing == Some(operation_id) {
            let code = self.code;
            return Box::pin(async move { Err(code) });
        }
        self.inner.run(node, operation_id, phase, timeout)
    }
}

pub type Events = Arc<Mutex<Vec<LifecycleEvent>>>;

pub async fn lifecycle_with(
    timings: LifecycleTimings,
    standby_actor: Arc<dyn ReadbackActor>,
) -> (Lifecycle, Events) {
    let events: Events = Arc::default();
    let sink = events.clone();
    let lifecycle = Lifecycle::new(
        lifecycle_pools().await,
        timings,
        Arc::new(DockerActor { user: "postgres" }),
        standby_actor,
        Box::new(move |event| sink.lock().expect("events").push(event)),
    );
    (lifecycle, events)
}

pub async fn lifecycle(timings: LifecycleTimings) -> (Lifecycle, Events) {
    lifecycle_with(timings, Arc::new(DockerActor { user: "postgres" })).await
}

pub fn codes(events: &Events) -> Vec<&'static str> {
    events
        .lock()
        .expect("events")
        .iter()
        .map(LifecycleEvent::code)
        .collect()
}

pub fn incident_reasons(events: &Events) -> Vec<&'static str> {
    events
        .lock()
        .expect("events")
        .iter()
        .filter_map(|event| match event {
            LifecycleEvent::Incident { reason, .. } => Some(*reason),
            _ => None,
        })
        .collect()
}

pub async fn now(admin: &PgPool) -> DateTime<Utc> {
    sqlx::query("SELECT clock_timestamp()")
        .fetch_one(admin)
        .await
        .expect("clock")
        .get(0)
}

pub async fn dataset(admin: &PgPool) -> Uuid {
    sqlx::query("SELECT dataset_id FROM journal.journal_meta")
        .fetch_one(admin)
        .await
        .expect("meta")
        .get(0)
}

/// Runs fixed fixture DDL (superuser), identifiers from constants only.
pub async fn ddl(pool: &PgPool, sql: String) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(pool)
        .await
        .map(|_| ())
}

/// (phase, node_slot, result, receipt sha hex, fence, replay, at) of the operation.
pub async fn phases(
    admin: &PgPool,
    operation_id: Uuid,
) -> Vec<(
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    DateTime<Utc>,
)> {
    sqlx::query("SELECT phase, node_slot, result, encode(receipt_sha256, 'hex'), fence_lsn::text, replay_lsn::text, at FROM journal.readback_phase WHERE operation_id = $1 ORDER BY at, record_id")
        .bind(operation_id)
        .fetch_all(admin)
        .await
        .expect("phases")
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4), row.get(5), row.get(6)))
        .collect()
}

pub async fn phase_names(admin: &PgPool, operation_id: Uuid) -> Vec<String> {
    phases(admin, operation_id)
        .await
        .into_iter()
        .map(|p| format!("{}:{}", p.0, p.2))
        .collect()
}

/// Whether the operation has a `standby_readback` record.
pub async fn standby_recorded(admin: &PgPool, pair: &Pair) -> bool {
    phase_names(admin, pair.operation_id)
        .await
        .iter()
        .any(|name| name.starts_with("standby_readback"))
}

/// (captured_at, event deadline, business deadline, digest hex, count).
pub async fn manifest(
    admin: &PgPool,
    operation_id: Uuid,
) -> Option<(DateTime<Utc>, DateTime<Utc>, DateTime<Utc>, String, i64)> {
    sqlx::query("SELECT captured_at, event_key_deadline, business_key_deadline, encode(manifest_sha256, 'hex'), inventory_count FROM journal.readback_manifest WHERE operation_id = $1")
        .bind(operation_id)
        .fetch_optional(admin)
        .await
        .expect("manifest")
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
}

/// Saved inventory: (path, relation kind, fork, segment, size).
pub async fn inventory(
    admin: &PgPool,
    operation_id: Uuid,
) -> Vec<(String, String, String, i64, i64)> {
    sqlx::query("SELECT 'base/' || (SELECT oid FROM pg_database WHERE datname = current_database()) || '/' || relfilenode || CASE fork WHEN 'main' THEN '' ELSE '_' || fork END || CASE WHEN segment = 0 THEN '' ELSE '.' || segment END, relation_kind, fork, segment, size_bytes FROM journal.readback_inventory WHERE operation_id = $1 ORDER BY item_no")
        .bind(operation_id)
        .fetch_all(admin)
        .await
        .expect("inventory")
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
        .collect()
}

pub const PGDATA: &str = "/var/lib/postgresql/18/docker";

pub fn docker(args: &[&str]) -> std::process::Output {
    std::process::Command::new("docker")
        .args(args)
        .output()
        .expect("docker")
}

pub fn exec(container: &str, user: &str, args: &[&str]) -> std::process::Output {
    let mut all = vec!["exec", "-u", user, container];
    all.extend_from_slice(args);
    docker(&all)
}

/// One measured line on stdout for `journal_e5.py` (timings, WAL tail).
pub fn report(line: &str) {
    use std::io::Write as _;
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
}

/// `lstat` of a relation path on a node: None = ENOENT; (size, blocks).
pub fn stat(container: &str, relative: &str) -> Option<(u64, u64)> {
    let path = format!("{PGDATA}/{relative}");
    let out = exec(container, "postgres", &["stat", "-c", "%s %b %F", &path]);
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(
            text.contains("No such file"),
            "stat failed other than ENOENT: {text}"
        );
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace();
    let size = parts.next().expect("size").parse().expect("size");
    let blocks = parts.next().expect("blocks").parse().expect("blocks");
    Some((size, blocks))
}

pub fn run_actor(
    container: &str,
    user: &str,
    operation_id: Uuid,
    phase: &str,
) -> (i32, Vec<u8>, String) {
    let out = exec(
        container,
        user,
        &[ACTOR_PROGRAM, &operation_id.to_string(), phase],
    );
    (
        out.status.code().unwrap_or(-1),
        out.stdout,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A hook that holds `point` once: `reached` fires, then waits for `release`.
pub struct Gate {
    pub reached: Arc<Notify>,
    pub release: Arc<Semaphore>,
}

pub fn gate(target: HookPoint) -> (Hooks, Gate) {
    let reached = Arc::new(Notify::new());
    let release = Arc::new(Semaphore::new(0));
    let (r, s) = (reached.clone(), release.clone());
    let hook: HookFn = Arc::new(move |point| {
        let (r, s) = (r.clone(), s.clone());
        Box::pin(async move {
            if point == target {
                r.notify_one();
                let _ = s.acquire().await.map(|permit| permit.forget());
            }
        })
    });
    (Hooks::new(hook), Gate { reached, release })
}

/// A hook that runs the async `action` at `point` (every time it is reached).
pub fn on<F>(target: HookPoint, action: F) -> Hooks
where
    F: Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync
        + 'static,
{
    let action = Arc::new(action);
    Hooks::new(Arc::new(move |point| {
        let action = action.clone();
        Box::pin(async move {
            if point == target {
                action().await;
            }
        })
    }))
}

/// Removes staged leaves left by a refused or interrupted scenario, so the
/// fixed staged names are free again (fixture cleanup as superuser).
pub async fn cleanup_staged(admin: &PgPool) {
    for (parent, name) in [
        ("dedup_event_key", "dedup_event_key_detaching"),
        ("dedup_business_key", "dedup_business_key_detaching"),
    ] {
        let attached: Option<bool> = sqlx::query("SELECT EXISTS (SELECT FROM pg_inherits WHERE inhrelid = c.oid) FROM pg_class c WHERE c.relnamespace = 'journal_part'::regnamespace AND c.relname = $1")
            .bind(name)
            .fetch_optional(admin)
            .await
            .expect("staged")
            .map(|row| row.get(0));
        match attached {
            None => continue,
            Some(true) => {
                let pending: bool = sqlx::query("SELECT inhdetachpending FROM pg_inherits WHERE inhrelid = ('journal_part.' || $1)::regclass")
                    .bind(name)
                    .fetch_one(admin)
                    .await
                    .expect("pending")
                    .get(0);
                let sql = if pending {
                    format!(
                        "ALTER TABLE journal.{parent} DETACH PARTITION journal_part.{name} FINALIZE"
                    )
                } else {
                    format!("ALTER TABLE journal.{parent} DETACH PARTITION journal_part.{name}")
                };
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                    .execute(admin)
                    .await
                    .expect("detach staged");
            }
            Some(false) => {}
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP TABLE journal_part.{name}"
        )))
        .execute(admin)
        .await
        .expect("drop staged");
    }
}

/// Takes the lifecycle key (10601, 3) on this journal_maint session through
/// `journal.lifecycle_leader_try()` (direct advisory functions are revoked),
/// waiting while another session still holds it.
pub async fn lead(connection: &mut sqlx::PgConnection) {
    for _ in 0..600 {
        let led: bool = sqlx::query_scalar("SELECT journal.lifecycle_leader_try()")
            .fetch_one(&mut *connection)
            .await
            .expect("leader");
        if led {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the lifecycle key (10601, 3) stays held by another session");
}

/// The lifecycle key has no release: it goes with the session. Closes the
/// leading session and waits until the server has freed the key.
pub async fn end_lead(admin: &PgPool, connection: sqlx::pool::PoolConnection<sqlx::Postgres>) {
    connection.close().await.expect("close the leading session");
    key_released(admin).await;
}

/// Waits until no session holds the lifecycle key (10601, 3).
pub async fn key_released(admin: &PgPool) {
    for _ in 0..100 {
        let held: bool = sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND classid = 10601 AND objid = 3 AND objsubid = 2 AND granted)")
            .fetch_one(admin)
            .await
            .expect("pg_locks");
        if !held {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the lifecycle key (10601, 3) outlived its session");
}

/// Terminates every journal_maint backend (a crashed lifecycle process).
pub async fn terminate_maint(admin: &PgPool) {
    sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = 'journal_maint' AND pid <> pg_backend_pid()")
        .execute(admin)
        .await
        .expect("terminate");
}

pub fn scaled(permille: u32) -> LifecycleTimings {
    LifecycleTimings::scaled(permille)
}

/// Passes that fill an empty 72 h horizon: 216 leaves, FORWARD_PER_TICK each.
const SETTLE_PASSES: usize = 40;

/// Admission state of the journal: `privacy_closed_at IS NULL`.
pub async fn admission_open(admin: &PgPool) -> bool {
    sqlx::query_scalar("SELECT privacy_closed_at IS NULL FROM journal.journal_meta")
        .fetch_one(admin)
        .await
        .expect("admission")
}

/// Fixture reset as superuser: earlier tests close admission on purpose and
/// it is sticky; a scenario that checks it stays open starts from open.
pub async fn reopen_admission(admin: &PgPool) {
    sqlx::query("UPDATE journal.journal_meta SET privacy_closed_at = NULL, privacy_close_reason = NULL WHERE privacy_closed_at IS NOT NULL")
        .execute(admin)
        .await
        .expect("reopen admission");
}

/// A lifecycle that already passed over what earlier tests left behind
/// (their due pairs and unfinished rounds) and reported it once, with the
/// forward horizon filled; admission is reopened afterwards, so the scenario
/// that follows sees only its own effects.
pub async fn settled(admin: &PgPool, timings: LifecycleTimings) -> (Lifecycle, Events) {
    settled_with(admin, timings, Arc::new(DockerActor { user: "postgres" })).await
}

/// `settled` with its own standby actor.
pub async fn settled_with(
    admin: &PgPool,
    timings: LifecycleTimings,
    standby_actor: Arc<dyn ReadbackActor>,
) -> (Lifecycle, Events) {
    let (mut lifecycle, events) = lifecycle_with(timings, standby_actor).await;
    for pass in 0..=SETTLE_PASSES {
        if pass > 0 && forward_complete(&mut lifecycle, admin).await {
            break;
        }
        // Leftovers end as outcomes (incidents, refusals), never as a pass
        // error; an error here is a broken fixture, not a scenario.
        if let Err(error) = lifecycle.tick().await {
            panic!(
                "settling pass {pass} over earlier tests' leftovers failed: {error:?} {:?}",
                codes(&events)
            );
        }
    }
    reopen_admission(admin).await;
    events.lock().expect("events").clear();
    (lifecycle, events)
}

/// Drops the leaves of the last `hours` hours of the 72 h forward horizon
/// (fixture DDL as superuser while the standby is in sync).
pub async fn drop_forward_tail(lifecycle: &mut Lifecycle, admin: &PgPool, hours: i64) {
    let from = floor_hour(now(admin).await) + Span::hours(72 - hours);
    let catalog = lifecycle.discover().await.expect("discover");
    for leaf in catalog.leaves.iter().filter(|leaf| leaf.hour >= from) {
        ddl(
            admin,
            format!(
                "DROP TABLE journal_part.{}_p{}",
                leaf.parent,
                leaf.hour.format("%Y%m%d%H")
            ),
        )
        .await
        .expect("drop a forward leaf");
    }
}

/// Every parent has every hour of `[floor(now), floor(now)+72h)`.
pub async fn forward_complete(lifecycle: &mut Lifecycle, admin: &PgPool) -> bool {
    let start = floor_hour(now(admin).await);
    let catalog = lifecycle.discover().await.expect("discover");
    (0..72).all(|offset| {
        PARENTS
            .iter()
            .all(|parent| catalog.leaf(parent, start + Span::hours(offset)).is_some())
    })
}

/// Undoes a standby outage even when the test panics half-way: unpauses the
/// container and resumes replay (synchronous, so it can run from `Drop`).
pub struct StandbyOutage;

impl Drop for StandbyOutage {
    fn drop(&mut self) {
        let container = standby_container();
        let _ = docker(&["unpause", &container]);
        let _ = exec(
            &container,
            "postgres",
            &[
                "psql",
                "-qAt",
                "-d",
                "journal_e5",
                "-c",
                "SELECT pg_wal_replay_resume()",
            ],
        );
    }
}

/// Ends the outage and waits until the standby is synchronous again and has
/// replayed everything flushed so far; otherwise the next test's superuser
/// commits wait on it.
pub async fn end_outage(admin: &PgPool, outage: StandbyOutage) {
    drop(outage);
    let flushed: String = sqlx::query_scalar("SELECT pg_current_wal_flush_lsn()::text")
        .fetch_one(admin)
        .await
        .expect("flush lsn");
    for _ in 0..600 {
        let in_sync: bool = sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_stat_replication WHERE sync_state = 'sync' AND replay_lsn >= $1::pg_lsn)")
            .bind(&flushed)
            .fetch_one(admin)
            .await
            .expect("replication");
        if in_sync {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the standby did not return to sync");
}

/// A hook that pauses WAL replay on the standby before the first DROP: the
/// standby keeps receiving (commits go on) but never reaches the fence. Only
/// once: a test may freeze the standby container afterwards.
pub fn pause_replay_before_drop(standby: PgPool) -> Hooks {
    let paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
    on(HookPoint::BeforeDrop, move || {
        let standby = standby.clone();
        let paused = paused.clone();
        Box::pin(async move {
            if !paused.swap(true, Ordering::SeqCst) {
                sqlx::query("SELECT pg_wal_replay_pause()")
                    .execute(&standby)
                    .await
                    .expect("pause replay");
            }
        })
    })
}

/// Drives each round until it is finished (the standby is back).
pub async fn finish(lifecycle: &mut Lifecycle, hours: &[DateTime<Utc>]) {
    for hour in hours {
        let mut outcome = None;
        for _ in 0..5 {
            let next = lifecycle.drive(*hour).await.expect("drive to the end");
            let finished = ended(&next);
            outcome = Some(next);
            if finished {
                break;
            }
        }
        assert!(outcome.as_ref().is_some_and(ended), "{hour}: {outcome:?}");
    }
}

/// No further step: finished now, or a round that had already recorded
/// `complete` (driving it again reports the machine's `Done`).
fn ended(outcome: &RoundOutcome) -> bool {
    outcome.finished() || *outcome == RoundOutcome::Unfinished("done")
}

/// The outcome of `operation_id` in a pass report and its position.
pub fn round_of(report: &TickReport, operation_id: Uuid) -> Option<(usize, &RoundOutcome)> {
    report
        .rounds
        .iter()
        .position(|(op, _)| *op == operation_id)
        .map(|at| (at, &report.rounds[at].1))
}
