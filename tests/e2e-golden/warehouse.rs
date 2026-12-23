//! The harness's own ClickHouse (run.py): logins, a clean state per case and
//! the raw rows the fixtures describe (`flags`, UA fields, visitor aliases).
//!
//! Query text is static (`sql/*.ch.sql`); values travel as server-side
//! `{name:Type}` parameters (ADR-0006 п. 11), table names as `Identifier`
//! parameters.
use super::journal::env;
use clickhouse::Client;
use metrilark_core::config::ClickHouseSettings;
use serde::Deserialize;
use uuid::Uuid;

/// The migrator's own ledger survives the per-case cleanup.
const MIGRATION_LEDGER: &str = "_metrilark_ch_migrations";
const STOP_MERGES: &str = include_str!("sql/stop_merges.ch.sql");
const ANALYTICS_TABLES: &str = include_str!("sql/analytics_tables.ch.sql");
const TRUNCATE: &str = include_str!("sql/truncate.ch.sql");
const RAW_ROWS: &str = include_str!("sql/raw_rows.ch.sql");
const DAYS: &str = include_str!("sql/days.ch.sql");
const PING: &str = include_str!("sql/ping.ch.sql");
const STOP_TTL_MERGES: &str = include_str!("sql/stop_ttl_merges.ch.sql");
/// How long a restarted ClickHouse may take to answer again.
const RESTART_WAIT: std::time::Duration = std::time::Duration::from_secs(180);

pub fn settings() -> ClickHouseSettings {
    ClickHouseSettings {
        url: env("METRILARK__CLICKHOUSE__URL").into(),
        user: env("METRILARK__CLICKHOUSE__USER"),
        database: env("METRILARK__CLICKHOUSE__DATABASE"),
        password: Some(env("METRILARK__CLICKHOUSE__PASSWORD").into()),
        password_file: None,
    }
}

/// A client under one of the logins of config/clickhouse/users.xml.
pub fn login(user: &str, password_var: &str) -> Client {
    Client::default()
        .with_url(env("METRILARK__CLICKHOUSE__URL"))
        .with_user(user)
        .with_password(env(password_var))
        .with_database(env("METRILARK__CLICKHOUSE__DATABASE"))
}

pub fn admin() -> Client {
    login(
        &env("METRILARK__CLICKHOUSE__USER"),
        "METRILARK__CLICKHOUSE__PASSWORD",
    )
}

pub fn worker() -> Client {
    login("worker", "METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD")
}

pub fn builder() -> Client {
    login("builder", "METRILARK_DEV_CLICKHOUSE_BUILDER_PASSWORD")
}

pub fn query_ro() -> Client {
    login("query_ro", "METRILARK_DEV_CLICKHOUSE_QUERY_RO_PASSWORD")
}

/// Migrates once and stops background merges for the whole run: TTLs
/// (`ingest_checkpoint`, `dirty_days`, `events_raw_staging`) are measured
/// from the fixtures' November dates and would expire rows mid-case, and no
/// reader depends on a merge (FINAL or merge functions).
pub async fn migrate() {
    metrilark_storage::clickhouse_migrations::migrate_clickhouse(&settings())
        .await
        .expect("migrate-clickhouse");
    admin()
        .query(STOP_MERGES)
        .execute()
        .await
        .expect("stop merges");
}

/// After a restart of the server (3-07 S5): waits until it answers, then
/// stops merges again, as `migrate` did at the start of the run. TTL merges
/// stay off across the restart through the stand's `clickhouse-ttl.xml`.
pub async fn await_restarted() {
    let admin = admin();
    let deadline = tokio::time::Instant::now() + RESTART_WAIT;
    loop {
        match admin.query(PING).fetch_one::<u8>().await {
            Ok(_) => break,
            Err(error) => assert!(
                tokio::time::Instant::now() < deadline,
                "ClickHouse did not answer within {RESTART_WAIT:?} of a restart: {error}"
            ),
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    admin
        .query(STOP_MERGES)
        .execute()
        .await
        .expect("stop merges after a restart");
    admin
        .query(STOP_TTL_MERGES)
        .execute()
        .await
        .expect("stop TTL merges after a restart");
}

/// Empties every analytics table of the database before a case.
pub async fn truncate() {
    let admin = admin();
    let tables: Vec<String> = admin
        .query(ANALYTICS_TABLES)
        .param("engine", "%MergeTree")
        .param("ledger", MIGRATION_LEDGER)
        .fetch_all()
        .await
        .expect("table list");
    assert!(
        tables.iter().any(|name| name == "events_raw"),
        "migrated analytics tables are missing: {tables:?}"
    );
    for table in tables {
        admin
            .query(TRUNCATE)
            .param("table", table.as_str())
            .execute()
            .await
            .unwrap_or_else(|error| panic!("truncate {table}: {error}"));
    }
}

/// What 3-07 compares of one stored event (fixtures/README.md, `inputs[]`).
/// `(environment_id, source_class, event_id, accepted_at)` is the accepted
/// identity: one event id may be accepted once per source class, environment
/// and acceptance (ADR-0002).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, clickhouse::Row)]
pub struct RawRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub environment_id: Uuid,
    pub source_class: String,
    pub event_id: String,
    /// `accepted_at` in microseconds since the epoch.
    pub accepted_micros: i64,
    /// `analytic_date` as `YYYY-MM-DD`.
    pub analytic_date: String,
    pub visitor_id: Option<u64>,
    pub late: bool,
    pub clock_skew: bool,
    pub browser: String,
    pub os: String,
    pub device_type: String,
}

/// Raw rows of one project, production and staging tables together.
pub async fn raw_rows(project: Uuid) -> Vec<RawRow> {
    admin()
        .query(RAW_ROWS)
        .param("project", project)
        .fetch_all()
        .await
        .expect("raw rows")
}

/// Where one project-day stands: written to `events_raw`, marked dirty,
/// built, or dirty past its current-version marker's cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DayStage {
    Raw,
    Dirty,
    Built,
    Stale,
}

#[derive(Debug, Deserialize, clickhouse::Row)]
struct DayRow {
    source: u8,
    #[serde(with = "clickhouse::serde::uuid")]
    environment_id: Uuid,
    day: String,
}

/// The (stage, environment, `analytic_date`) triples of one project.
pub async fn days(project: Uuid) -> Vec<(DayStage, Uuid, String)> {
    admin()
        .query(DAYS)
        .param("project", project)
        .param("metrics_v", metrilark_processing::CURRENT_METRICS_V)
        .fetch_all::<DayRow>()
        .await
        .expect("days")
        .into_iter()
        .map(|row| {
            let stage = match row.source {
                1 => DayStage::Raw,
                2 => DayStage::Dirty,
                3 => DayStage::Built,
                4 => DayStage::Stale,
                other => panic!("days.ch.sql: unknown source {other}"),
            };
            (stage, row.environment_id, row.day)
        })
        .collect()
}
