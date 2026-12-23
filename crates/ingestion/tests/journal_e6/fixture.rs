//! E6 fixture as the trusted owner (`postgres`): per-test reset, synthetic
//! journal rows with exact `record_bytes`, cursor/processed edits that stand
//! in for the worker (3-02), and reads of every sampler table.
use crate::support::{env, exec};
use chrono::{DateTime, Utc};
use metrilark_ingestion::budget_sampler::Lane;
use metrilark_ingestion::journal_pg::{BudgetRefusal, BudgetSnapshotReader, Observation, evaluate};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{PgConnection, PgPool, Row as _};
use std::collections::BTreeMap;
use std::future::Future;
use std::str::FromStr;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

pub const fn organization(n: u8) -> Uuid {
    Uuid::from_u128(0x7000_0000_0000_4000_8000_0000_0000_e600 | n as u128)
}

pub const fn project(n: u8) -> Uuid {
    Uuid::from_u128(0x8000_0000_0000_4000_8000_0000_0000_e600 | n as u128)
}

/// Every test starts from a healthy two-node fixture (E4 reset) with an empty
/// journal, a ⊥ `journal_cursor`, no sampler state and no sampler session.
pub async fn reset() -> PgPool {
    let admin = crate::e4::reset().await;
    terminate_samplers(&admin).await;
    exec(
        &admin,
        "TRUNCATE journal.event, journal.dedup_event_key, journal.dedup_business_key; \
         DELETE FROM journal.sampler_cursor; DELETE FROM journal.org_accepted_bytes; \
         DELETE FROM journal.org_processed_bytes; DELETE FROM journal.quota_usage; \
         DELETE FROM journal.key_usage; DELETE FROM journal.ingest_heartbeat; \
         DELETE FROM journal.budget_snapshot; DELETE FROM journal.guard_disk; \
         DELETE FROM journal.durability_log; \
         UPDATE journal.journal_meta SET generation = 1, epoch = 1, phase = 'active', operation_id = NULL; \
         UPDATE journal.journal_cursor SET dataset_id = (SELECT dataset_id FROM journal.journal_meta), \
           activation_id = (SELECT activation_id FROM journal.journal_meta), epoch = 1, \
           txid = NULL, seq = NULL, certificate_kind = 'bootstrap', \
           closed_h = NULL, prefix_receipt_id = NULL, timestamp_state = 'bottom', accepted_at = NULL, \
           processed_until = NULL; \
         ALTER ROLE budget_sampler SET idle_in_transaction_session_timeout = '5s'; \
         DROP POLICY IF EXISTS e6_owner ON journal.dedup_event_key; \
         DROP POLICY IF EXISTS e6_all ON journal.dedup_event_key; \
         ALTER TABLE journal.dedup_event_key DISABLE ROW LEVEL SECURITY",
    )
    .await
    .expect("E6 reset");
    admin
}

/// Ends every `budget_sampler` backend (left over by a previous test).
pub async fn terminate_samplers(admin: &PgPool) {
    exec(
        admin,
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = 'budget_sampler'",
    )
    .await
    .expect("terminate");
    eventually(
        "no budget_sampler backend",
        Duration::from_secs(10),
        || async { backends(admin, "budget_sampler").await == 0 },
    )
    .await;
}

pub async fn exec_ok(admin: &PgPool, sql: &str) {
    exec(admin, sql).await.expect("fixture SQL");
}

/// Backend pid holding the sampler leader lock `(10601, 5)`.
pub async fn leader_pid(admin: &PgPool) -> Option<i32> {
    sqlx::query_scalar("SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND classid = 10601 AND objid = 5 AND objsubid = 2 AND granted")
        .fetch_optional(admin)
        .await
        .expect("pg_locks")
}

pub async fn backends(admin: &PgPool, role: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE usename = $1")
        .bind(role)
        .fetch_one(admin)
        .await
        .expect("activity")
}

pub async fn eventually<F, Fut>(label: &str, within: Duration, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + within;
    while !check().await {
        assert!(Instant::now() < deadline, "timed out: {label}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub async fn now(admin: &PgPool) -> DateTime<Utc> {
    sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(admin)
        .await
        .expect("clock")
}

pub async fn hour_start(admin: &PgPool) -> DateTime<Utc> {
    sqlx::query_scalar("SELECT date_trunc('hour', clock_timestamp(), 'UTC')")
        .fetch_one(admin)
        .await
        .expect("hour")
}

/// One kind of synthetic journal row; `record_bytes` = payload + 120.
#[derive(Clone, Copy, Debug)]
pub struct Rows {
    pub organization: Uuid,
    pub project: Uuid,
    pub env_kind: i16,
    pub source_class: i16,
    pub bill_class: i16,
    pub record_bytes: i64,
    pub accepted_at: DateTime<Utc>,
    pub count: i64,
}

impl Rows {
    pub fn new(organization: Uuid, lane: Lane, record_bytes: i64, at: DateTime<Utc>) -> Self {
        Self {
            organization,
            project: project(1),
            env_kind: if lane == Lane::Main { 1 } else { 2 },
            source_class: 1,
            bill_class: 1,
            record_bytes,
            accepted_at: at,
            count: 1,
        }
    }

    pub fn lane(&self) -> Lane {
        Lane::of(self.env_kind, self.bill_class)
    }

    pub fn total(&self) -> i64 {
        self.record_bytes * self.count
    }
}

/// A journal position as decimal `xid8` text and `seq`.
pub type Position = (String, i64);

/// Inserts in the open transaction of `connection` (one txid for all rows,
/// seq ascending); large payloads are zeros under lz4, so a 64 MiB row
/// costs kilobytes of storage. Returns the last position.
pub async fn insert_on(connection: &mut PgConnection, rows: &[Rows]) -> Position {
    exec(
        &mut *connection,
        "SET LOCAL default_toast_compression = 'lz4'",
    )
    .await
    .expect("lz4");
    let mut last = None;
    for row in rows {
        let inserted = sqlx::query("INSERT INTO journal.event (accepted_at, organization_id, project_id, environment_id, env_kind, source_class, bill_class, event_id, generation, analytic_date, tariff_rules_version, schema_version, cleaner_version, payload_format, batch_index, record_bytes, late, clock_skew, has_business_key, payload) SELECT $1, $2, $3, gen_random_uuid(), $4, $5, $6, 'e6-' || gen_random_uuid()::text, 1, ($1 AT TIME ZONE 'UTC')::date, 1, 1, 1, 1, 0, $7::integer, false, false, false, convert_to(repeat('x', ($7 - 120)::integer), 'UTF8') FROM generate_series(1, $8::bigint) RETURNING txid::text, seq")
            .bind(row.accepted_at)
            .bind(row.organization)
            .bind(row.project)
            .bind(row.env_kind)
            .bind(row.source_class)
            .bind(row.bill_class)
            .bind(row.record_bytes)
            .bind(row.count)
            .fetch_all(&mut *connection)
            .await
            .expect("insert journal rows");
        last = inserted
            .iter()
            .map(|r| (r.get::<String, _>(0), r.get::<i64, _>(1)))
            .max_by_key(|(_, seq)| *seq)
            .or(last);
    }
    last.expect("at least one row")
}

/// Commits `rows` in one transaction.
pub async fn insert(admin: &PgPool, rows: &[Rows]) -> Position {
    let mut transaction = admin.begin().await.expect("begin");
    let last = insert_on(&mut transaction, rows).await;
    transaction.commit().await.expect("commit rows");
    last
}

/// Expected (organization, lane) sums of `rows`, lanes by [`Lane::of`].
pub fn lanes(rows: &[Rows]) -> BTreeMap<(Uuid, i16), i64> {
    let mut sums = BTreeMap::new();
    for row in rows {
        *sums
            .entry((row.organization, row.lane().code()))
            .or_insert(0) += row.total();
    }
    sums
}

pub async fn accepted(admin: &PgPool) -> BTreeMap<(Uuid, i16), i64> {
    sqlx::query(
        "SELECT organization_id, lane, bytes FROM journal.org_accepted_bytes WHERE bytes <> 0",
    )
    .fetch_all(admin)
    .await
    .expect("accepted")
    .iter()
    .map(|r| ((r.get(0), r.get(1)), r.get(2)))
    .collect()
}

pub async fn set_accepted(admin: &PgPool, organization: Uuid, lane: Lane, bytes: i64) {
    sqlx::query("INSERT INTO journal.org_accepted_bytes (organization_id, lane, bytes) VALUES ($1, $2, $3) ON CONFLICT (organization_id, lane) DO UPDATE SET bytes = EXCLUDED.bytes")
        .bind(organization)
        .bind(lane.code())
        .bind(bytes)
        .execute(admin)
        .await
        .expect("accepted");
}

/// Stand-in for worker 3-02: `org_processed_bytes` of one lane.
pub async fn set_processed(admin: &PgPool, organization: Uuid, lane: Lane, bytes: i64) {
    sqlx::query("INSERT INTO journal.org_processed_bytes (organization_id, lane, bytes) VALUES ($1, $2, $3) ON CONFLICT (organization_id, lane) DO UPDATE SET bytes = EXCLUDED.bytes")
        .bind(organization)
        .bind(lane.code())
        .bind(bytes)
        .execute(admin)
        .await
        .expect("processed");
}

/// Stand-in for `commit_processing` (3-02): `journal_cursor` J at a real
/// position with a processed certificate.
pub async fn set_journal_cursor(admin: &PgPool, (txid, seq): &Position) {
    sqlx::query("UPDATE journal.journal_cursor SET txid = $1::xid8, seq = $2, certificate_kind = 'processed', closed_h = $1::xid8, timestamp_state = 'known', accepted_at = (SELECT e.accepted_at FROM journal.event e WHERE e.txid = $1::xid8 AND e.seq = $2), processed_until = clock_timestamp() - interval '31 seconds'")
        .bind(txid)
        .bind(seq)
        .execute(admin)
        .await
        .expect("journal_cursor");
}

/// `sampler_cursor` as (txid, seq); outer `None` without a row.
pub async fn sampler_cursor(admin: &PgPool) -> Option<Option<Position>> {
    sqlx::query("SELECT txid::text, seq FROM journal.sampler_cursor")
        .fetch_optional(admin)
        .await
        .expect("sampler_cursor")
        .map(|r| {
            let txid: Option<String> = r.get(0);
            txid.map(|txid| (txid, r.get(1)))
        })
}

pub async fn await_cursor(admin: &PgPool, position: &Position, within: Duration) {
    eventually("sampler_cursor reaches the position", within, || async {
        sampler_cursor(admin).await == Some(Some(position.clone()))
    })
    .await;
}

pub async fn written_at(admin: &PgPool) -> Option<DateTime<Utc>> {
    sqlx::query_scalar("SELECT written_at FROM journal.budget_snapshot WHERE scope = 'global'")
        .fetch_optional(admin)
        .await
        .expect("written_at")
}

/// A cycle that read after this call committed: two `written_at` advances
/// (the first committed cycle may have read its snapshot before the call).
pub async fn await_cycle(admin: &PgPool, within: Duration) {
    for _ in 0..2 {
        let after = now(admin).await;
        eventually("a cycle committed", within, || async {
            written_at(admin).await.is_some_and(|at| at > after)
        })
        .await;
    }
}

/// The sampler counted up to `position` and published once more after it.
pub async fn settle(admin: &PgPool, position: &Position) {
    await_cursor(admin, position, Duration::from_secs(60)).await;
    await_cycle(admin, Duration::from_secs(10)).await;
}

/// One `budget_snapshot` row as written (scope, organization, numbers, mode).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRow {
    pub scope: String,
    pub organization: Option<Uuid>,
    /// unprocessed, organization_unprocessed, side_pool, organization_side,
    /// key, organization_key, free, n_live, horizon_lag_ms.
    pub values: [i64; 9],
    pub mode: String,
    pub written_at: DateTime<Utc>,
}

pub async fn snapshot(admin: &PgPool) -> Vec<SnapshotRow> {
    sqlx::query("SELECT scope, organization_id, unprocessed_bytes, organization_unprocessed_bytes, side_pool_bytes, organization_side_bytes, key_bytes, organization_key_bytes, free_bytes, n_live, horizon_lag_ms, mode, written_at FROM journal.budget_snapshot ORDER BY scope, organization_id")
        .fetch_all(admin)
        .await
        .expect("snapshot")
        .iter()
        .map(|r| SnapshotRow {
            scope: r.get(0),
            organization: r.get(1),
            values: std::array::from_fn(|i| r.get(i + 2)),
            mode: r.get(11),
            written_at: r.get(12),
        })
        .collect()
}

pub async fn global(admin: &PgPool) -> SnapshotRow {
    snapshot(admin)
        .await
        .into_iter()
        .find(|row| row.scope == "global")
        .expect("global snapshot row")
}

/// Pool of actual `ingest_writer` sessions: the snapshot reader of ingestion.
pub async fn ingest_pool() -> PgPool {
    let options = PgConnectOptions::from_str(&env("METRILARK_E3_INGEST_URL"))
        .expect("ingest url")
        .ssl_mode(PgSslMode::Disable);
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .expect("ingest pool")
}

/// Real snapshot → `BudgetSnapshotReader` → `evaluate`, observed now.
pub async fn verdict(
    reader: &mut BudgetSnapshotReader,
    organization: Uuid,
    lane: Lane,
) -> Result<(), BudgetRefusal> {
    reader.refresh().await.expect("snapshot read");
    evaluate(reader.observe(Instant::now()), organization, lane)
}

pub fn fresh(observation: Observation<'_>) -> bool {
    matches!(observation, Observation::Fresh { .. })
}
