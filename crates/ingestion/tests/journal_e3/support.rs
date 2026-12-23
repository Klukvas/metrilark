//! Shared E3 fixture access: admin/ingest pools, proxied engines, a reference
//! resolver and standby control. Values are synthetic; no PII is involved.
#[path = "adapter.rs"]
pub mod adapter;

use crate::proxy::Proxy;
use chrono::{DateTime, Utc};
use metrilark_ingestion::journal_pg::{
    BusinessGroup, BusinessKeyInsert, Deadlines, DurabilityBarrier, EngineError, EventGroup,
    EventKeyInsert, InsertPlan, JournalOrigin, KeyRequest, PayloadFormat, PgJournalEngine,
    RecordInsert, ResolveInput, TestHooks, WriteFailure, WriteOutcome, WriteRequest,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{PgPool, Row};
use std::net::{SocketAddr, ToSocketAddrs};
use std::process::Command;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::Instant;
use uuid::Uuid;

pub const ORGANIZATION: Uuid = Uuid::from_u128(0x7000_0000_0000_4000_8000_0000_0000_00e3);
pub const PROJECT: Uuid = Uuid::from_u128(0x8000_0000_0000_4000_8000_0000_0000_00e3);

pub fn env(name: &str) -> String {
    std::env::var(name)
        .unwrap_or_else(|_| panic!("{name} is required: run scripts/ci/journal_e3.py"))
}

pub async fn admin() -> PgPool {
    let options = PgConnectOptions::from_str(&env("METRILARK_E3_ADMIN_URL"))
        .expect("admin url")
        .ssl_mode(PgSslMode::Disable);
    PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .expect("admin pool")
}

fn ingest_options() -> PgConnectOptions {
    PgConnectOptions::from_str(&env("METRILARK_E3_INGEST_URL"))
        .expect("ingest url")
        .ssl_mode(PgSslMode::Disable)
}

/// One direct actual `ingest_writer` LOGIN session (no proxy, no engine).
pub async fn ingest_connection() -> sqlx::PgConnection {
    use sqlx::Connection;
    sqlx::PgConnection::connect_with(&ingest_options())
        .await
        .expect("ingest_writer LOGIN")
}

pub fn primary_address() -> SocketAddr {
    let options = ingest_options();
    (options.get_host(), options.get_port())
        .to_socket_addrs()
        .expect("resolve")
        .next()
        .expect("address")
}

/// Engine over a proxied pool of actual `ingest_writer` sessions.
pub struct Harness {
    pub engine: PgJournalEngine,
    pub proxy: Arc<Proxy>,
    pub origin: JournalOrigin,
}

pub async fn harness(max_connections: u32, deadlines: Deadlines, hooks: TestHooks) -> Harness {
    let proxy = Arc::new(Proxy::start(primary_address()).await);
    let options = ingest_options().host("127.0.0.1").port(proxy.port);
    let pool = PgPoolOptions::new()
        .max_connections(max_connections)
        .min_connections(0)
        .acquire_timeout(Duration::from_secs(5))
        .connect_lazy_with(options);
    let origin = origin(&admin().await).await;
    Harness {
        engine: PgJournalEngine::with_test_hooks(pool, deadlines, hooks),
        proxy,
        origin,
    }
}

pub async fn origin(admin: &PgPool) -> JournalOrigin {
    let row = sqlx::query("SELECT dataset_id, activation_id, epoch FROM journal.journal_meta")
        .fetch_one(admin)
        .await
        .expect("meta");
    JournalOrigin {
        dataset_id: row.get(0),
        activation_id: row.get(1),
        epoch: row.get(2),
    }
}

/// Distinct synthetic identifiers per call (environment, event ids).
pub fn unique() -> u128 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    (nanos << 16) ^ u128::from(COUNTER.fetch_add(1, Ordering::SeqCst))
}

pub fn environment() -> Uuid {
    Uuid::from_u128(unique())
}

pub fn event_id(label: &str) -> String {
    format!("e3-{label}-{:016x}", unique() as u64)
}

/// Tags of the live kids, oldest first: the last one is the current kid's,
/// the one a new key is stored under (ADR-0002 §8).
#[derive(Clone, Debug)]
pub struct Business {
    pub name: String,
    pub tags: Vec<(i16, [u8; 16])>,
}

#[derive(Clone, Debug)]
pub struct Event {
    pub id: String,
    pub fp: [u8; 16],
    pub business: Option<Business>,
}

impl Event {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            fp: [0x11; 16],
            business: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Accepted,
    Duplicate {
        accepted_at: DateTime<Utc>,
        business: bool,
    },
    Conflict,
}

#[derive(Clone, Debug)]
pub struct Batch {
    pub environment: Uuid,
    pub source_class: i16,
    pub events: Vec<Event>,
}

impl Batch {
    /// A business key exists only for a trusted server (ADR-0002 §8), so a
    /// batch that carries one is `trusted_server` (2), else `public_browser`.
    pub fn new(environment: Uuid, events: Vec<Event>) -> Self {
        let trusted = events.iter().any(|event| event.business.is_some());
        Self {
            environment,
            source_class: if trusted { 2 } else { 1 },
            events,
        }
    }

    pub fn request(&self, origin: JournalOrigin, body_completed: Instant) -> WriteRequest {
        let businesses = self
            .events
            .iter()
            .filter_map(|event| event.business.as_ref())
            .map(|business| BusinessGroup {
                environment_id: self.environment,
                name: business.name.clone(),
                tags: business.tags.iter().map(|(_, tag)| *tag).collect(),
            })
            .collect();
        WriteRequest {
            body_completed,
            origin,
            keys: KeyRequest {
                events: vec![EventGroup {
                    environment_id: self.environment,
                    source_class: self.source_class,
                    event_ids: self.events.iter().map(|event| event.id.clone()).collect(),
                }],
                businesses,
            },
            // The reference path always waits for the standby. The adapter
            // rerun goes through the product writer, which allows the skip.
            barrier: DurabilityBarrier::Required,
        }
    }

    /// Reference resolver: event id first, then business tags of any live kid.
    pub fn resolve(&self, input: ResolveInput<'_>) -> InsertPlan<Vec<Outcome>> {
        let mut plan = InsertPlan {
            output: Vec::new(),
            event_keys: Vec::new(),
            business_keys: Vec::new(),
            records: Vec::new(),
        };
        for (index, event) in self.events.iter().enumerate() {
            let stored = input
                .matches
                .events
                .iter()
                .find(|key| key.event_id == event.id && key.source_class == self.source_class);
            if let Some(stored) = stored {
                let outcome = if stored.fp_tag == event.fp {
                    Outcome::Duplicate {
                        accepted_at: stored.accepted_at,
                        business: false,
                    }
                } else {
                    Outcome::Conflict
                };
                plan.output.push(outcome);
                continue;
            }
            if let Some(business) = &event.business {
                let found = input.matches.businesses.iter().find(|key| {
                    key.name == business.name
                        && business.tags.iter().any(|(_, tag)| key.bk_tag == tag)
                });
                if let Some(found) = found {
                    plan.output.push(Outcome::Duplicate {
                        accepted_at: found.accepted_at,
                        business: true,
                    });
                    continue;
                }
            }
            self.accept(&mut plan, index, event, input.received_at);
        }
        plan
    }

    fn accept(
        &self,
        plan: &mut InsertPlan<Vec<Outcome>>,
        index: usize,
        event: &Event,
        received_at: DateTime<Utc>,
    ) {
        plan.output.push(Outcome::Accepted);
        plan.event_keys.push(EventKeyInsert {
            environment_id: self.environment,
            source_class: self.source_class,
            event_id: event.id.clone(),
            organization_id: ORGANIZATION,
            fp_tag: event.fp,
            kid: 1,
            fp_v: 1,
            cleaner_version: 1,
        });
        if let Some(business) = &event.business {
            for (kid, tag) in &business.tags {
                plan.business_keys.push(BusinessKeyInsert {
                    environment_id: self.environment,
                    name: business.name.clone(),
                    bk_tag: *tag,
                    kid: *kid,
                    organization_id: ORGANIZATION,
                    original_event_id: event.id.clone(),
                });
            }
        }
        plan.records.push(record(
            self.environment,
            self.source_class,
            &event.id,
            event.business.is_some(),
            index,
            received_at,
        ));
    }
}

pub fn record(
    environment: Uuid,
    source_class: i16,
    id: &str,
    business: bool,
    index: usize,
    received_at: DateTime<Utc>,
) -> RecordInsert {
    RecordInsert {
        organization_id: ORGANIZATION,
        project_id: PROJECT,
        environment_id: environment,
        env_kind: 1,
        source_class,
        bill_class: 1,
        event_id: id.to_owned(),
        generation: 1,
        analytic_date: received_at.date_naive(),
        tariff_rules_version: 1,
        schema_version: 1,
        cleaner_version: 1,
        payload_format: PayloadFormat::V1,
        batch_index: i16::try_from(index).expect("batch index"),
        late: false,
        clock_skew: false,
        has_business_key: business,
        payload: br#"{"name":"page_view"}"#.to_vec(),
    }
}

pub type Written = Result<WriteOutcome<Vec<Outcome>>, WriteFailure<()>>;

/// One batch: through the engine with the reference resolver, or, in the
/// adapter rerun, through the product writer on the same engine.
pub async fn write(harness: &Harness, batch: &Batch, body_completed: Instant) -> Written {
    if adapter::enabled() {
        return adapter::write(harness, batch, body_completed).await;
    }
    write_reference(harness, batch, body_completed).await
}

/// The engine with the reference resolver and a required barrier, in both runs.
pub async fn write_reference(harness: &Harness, batch: &Batch, body_completed: Instant) -> Written {
    let batch_for_resolver = batch.clone();
    harness
        .engine
        .write(
            batch.request(harness.origin, body_completed),
            move |input| Ok(batch_for_resolver.resolve(input)),
        )
        .await
}

pub async fn write_now(harness: &Harness, batch: &Batch) -> Written {
    write(harness, batch, Instant::now()).await
}

pub fn engine_error(result: Written) -> EngineError {
    match result {
        Err(WriteFailure::Engine(error)) => error,
        Err(WriteFailure::Refused(())) => panic!("unexpected resolver refusal"),
        Ok(outcome) => panic!("unexpected ACK: {:?}", outcome.output),
    }
}

pub fn outcomes(result: Written) -> (Vec<Outcome>, DateTime<Utc>) {
    match result {
        Ok(outcome) => (outcome.output, outcome.received_at),
        Err(failure) => panic!("expected ACK, got {failure:?}"),
    }
}

pub async fn count_events(admin: &PgPool, id: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM journal.event WHERE event_id = $1")
        .bind(id)
        .fetch_one(admin)
        .await
        .expect("count")
}

pub async fn count_event_keys(admin: &PgPool, id: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM journal.dedup_event_key WHERE event_id = $1")
        .bind(id)
        .fetch_one(admin)
        .await
        .expect("count")
}

fn docker(args: &[&str]) {
    let status = Command::new("docker")
        .args(args)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("docker");
    assert!(status.success(), "docker {args:?} failed");
}

/// Restores the standby on drop, also after a failed assertion.
pub struct Standby {
    paused: bool,
    stopped: bool,
}

impl Standby {
    pub fn pause() -> Self {
        docker(&["pause", &env("METRILARK_E3_STANDBY_CONTAINER")]);
        Self {
            paused: true,
            stopped: false,
        }
    }

    pub fn stop() -> Self {
        docker(&["stop", "-t", "20", &env("METRILARK_E3_STANDBY_CONTAINER")]);
        Self {
            paused: false,
            stopped: true,
        }
    }

    pub fn resume(&mut self) {
        let name = env("METRILARK_E3_STANDBY_CONTAINER");
        if self.paused {
            docker(&["unpause", &name]);
            self.paused = false;
        }
        if self.stopped {
            docker(&["start", &name]);
            self.stopped = false;
        }
    }
}

impl Drop for Standby {
    fn drop(&mut self) {
        self.resume();
    }
}

/// Waits until a synchronous streaming standby has flushed everything.
pub async fn await_sync_standby(admin: &PgPool) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let ready: bool = sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_stat_replication WHERE sync_state = 'sync' AND state = 'streaming' AND flush_lsn >= pg_current_wal_flush_lsn())")
            .fetch_one(admin)
            .await
            .expect("replication state");
        if ready {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "standby did not return to sync streaming"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Waits until a predicate over pg_stat_activity of ingest_writer holds.
pub async fn await_activity(admin: &PgPool, predicate: &str) -> i32 {
    let sql = format!(
        "SELECT pid FROM pg_stat_activity WHERE usename = 'ingest_writer' AND {predicate} LIMIT 1"
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(pid) = sqlx::query_scalar::<_, i32>(sqlx::AssertSqlSafe(sql.clone()))
            .fetch_optional(admin)
            .await
            .expect("activity")
        {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "activity never matched: {predicate}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub async fn backend_alive(admin: &PgPool, pid: i32) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_stat_activity WHERE pid = $1)")
        .bind(pid)
        .fetch_one(admin)
        .await
        .expect("activity")
}

pub async fn await_backend_gone(admin: &PgPool, pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while backend_alive(admin, pid).await {
        assert!(
            Instant::now() < deadline,
            "discarded backend {pid} is still alive"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub fn production() -> Deadlines {
    Deadlines::PRODUCTION
}

pub fn sqlstate(error: &sqlx::Error) -> String {
    error
        .as_database_error()
        .and_then(|e| e.code())
        .map(|c| c.into_owned())
        .unwrap_or_default()
}

/// Fixture leaves are named by their UTC hour (scripts/ci/journal_e3.py).
pub fn event_leaf() -> String {
    format!("e3_event_{}", Utc::now().format("%Y%m%d%H"))
}

/// Fixture SQL text (possibly several statements) over the simple protocol.
pub async fn exec<'c, E>(executor: E, sql: &str) -> Result<(), sqlx::Error>
where
    E: sqlx::Executor<'c, Database = sqlx::Postgres>,
{
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(executor)
        .await
        .map(|_| ())
}

/// Waits until no ingest_writer backend matches (e.g. a discarded session's
/// server-side lock wait has ended).
pub async fn await_no_activity(admin: &PgPool, predicate: &str) {
    let sql = format!(
        "SELECT count(*) FROM pg_stat_activity WHERE usename = 'ingest_writer' AND {predicate}"
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.clone()))
            .fetch_one(admin)
            .await
            .expect("activity");
        if count == 0 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "activity still present: {predicate}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub async fn count_business_keys(admin: &PgPool, original_event_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM journal.dedup_business_key WHERE original_event_id = $1",
    )
    .bind(original_event_id)
    .fetch_one(admin)
    .await
    .expect("count")
}

/// Detaches the fixture leaves (`e3_<kind>_YYYYMMDDHH`) of `parent` for the
/// current and the next UTC hour, so a primary `received_at` just after an
/// hour boundary cannot land in an attached leaf. Returns the re-attach
/// statements with the exact bounds.
pub async fn detach_current_leaf(admin: &PgPool, parent: &str, kind: &str) -> Vec<String> {
    let current = chrono::DurationRound::duration_trunc(Utc::now(), chrono::Duration::hours(1))
        .expect("hour start");
    let mut attach = Vec::new();
    for hour in [current, current + chrono::Duration::hours(1)] {
        let leaf = format!("e3_{kind}_{}", hour.format("%Y%m%d%H"));
        exec(
            admin,
            &format!("ALTER TABLE journal.{parent} DETACH PARTITION journal.\"{leaf}\""),
        )
        .await
        .expect("detach");
        attach.push(format!(
            "ALTER TABLE journal.{parent} ATTACH PARTITION journal.\"{leaf}\" FOR VALUES FROM ('{}') TO ('{}')",
            hour.to_rfc3339(),
            (hour + chrono::Duration::hours(1)).to_rfc3339()
        ));
    }
    attach
}
