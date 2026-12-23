//! PostgreSQL helpers for the S4 cycle live harness.
//!
//! This module is PG-only (sqlx server-side parameters). Keep it free of the
//! analytics warehouse client name so template lint does not treat `.bind()` as
//! client-side substitution.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::json;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};
use uuid::Uuid;

pub fn s4_journal_configured() -> bool {
    std::env::var("METRILARK_S4_JOURNAL_PORT").is_ok()
        && std::env::var("METRILARK_S4_JOURNAL_DATABASE").is_ok()
}

fn journal_options(role: &str) -> PgConnectOptions {
    let host = std::env::var("METRILARK_S4_JOURNAL_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port: u16 = std::env::var("METRILARK_S4_JOURNAL_PORT")
        .expect("METRILARK_S4_JOURNAL_PORT")
        .parse()
        .expect("port");
    let database = std::env::var("METRILARK_S4_JOURNAL_DATABASE").expect("database");
    PgConnectOptions::new()
        .host(&host)
        .port(port)
        .username(role)
        .password("unused-trust")
        .database(&database)
}

/// A pool of `role` with at most `max` connections, like the worker's.
pub async fn role_pool(role: &str, max: u32) -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(max)
        .connect_with(journal_options(role))
        .await
        .unwrap_or_else(|e| panic!("pool {role}: {e}"))
}

pub async fn connect_role(role: &str) -> PgConnection {
    PgConnection::connect_with(&journal_options(role))
        .await
        .unwrap_or_else(|e| panic!("connect {role}: {e}"))
}

/// Valid `payload_format=1` body so mapping lands in `events_raw` (not quarantine).
/// `record_bytes` must equal `octet_length(payload) + 120`.
fn event_payload(day_start: &str, occurred_ms: i64) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "name": "pageview",
        "occurred_at": occurred_ms,
        "project_tz": "UTC",
        "day_start": day_start,
        "config_version": 4,
        "redacted_rules": {},
        "redacted_keys": {},
        "removed_keys": [],
        "device_type": "desktop",
        "properties": {"plan": "pro"}
    }))
    .expect("payload")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgCycleState {
    pub cursor_txid: Option<String>,
    pub cursor_seq: Option<i64>,
    pub high_txid: Option<String>,
    pub high_seq: Option<i64>,
    pub org_bytes: i64,
}

pub async fn meta_ids(conn: &mut PgConnection) -> (Uuid, Uuid) {
    let row = sqlx::query("SELECT dataset_id, activation_id FROM journal.journal_meta")
        .fetch_one(&mut *conn)
        .await
        .expect("meta");
    (row.get(0), row.get(1))
}

pub async fn read_pg_state(conn: &mut PgConnection) -> PgCycleState {
    let row = sqlx::query(
        "SELECT c.txid::text, c.seq, h.txid::text, h.seq, \
                COALESCE((SELECT sum(bytes)::bigint FROM journal.org_processed_bytes), 0) \
         FROM journal.journal_cursor c CROSS JOIN journal.processing_highwater h",
    )
    .fetch_one(&mut *conn)
    .await
    .expect("pg state");
    PgCycleState {
        cursor_txid: row.get(0),
        cursor_seq: row.get(1),
        high_txid: row.get(2),
        high_seq: row.get(3),
        org_bytes: row.get(4),
    }
}

/// Attach a one-day `journal.event` leaf so fixtures can use dates other than
/// the seeded `first_event_leaf` (2026-01-01). Needed when analytics quarantine
/// TTL (`accepted_at + 14 days`) must still hold the row under wall-clock "now".
async fn ensure_event_day_partition(admin: &mut PgConnection, day: NaiveDate) {
    let start = day.and_hms_opt(0, 0, 0).expect("midnight").and_utc();
    let end = (day + chrono::Duration::days(1))
        .and_hms_opt(0, 0, 0)
        .expect("next midnight")
        .and_utc();
    let leaf = format!("event_day_{}", day.format("%Y%m%d"));
    let sql = format!(
        "CREATE TABLE IF NOT EXISTS journal.{leaf} PARTITION OF journal.event \
         FOR VALUES FROM ('{start}') TO ('{end}')",
        start = start.format("%Y-%m-%d %H:%M:%S+00"),
        end = end.format("%Y-%m-%d %H:%M:%S+00"),
    );
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(&mut *admin)
        .await
        .unwrap_or_else(|e| panic!("event day partition {day}: {e}"));
}

/// Midnight UTC `days_ago` days before today, with a `journal.event` leaf of
/// that day. The analytics store drops rows by their event day (`quarantine` after 14
/// days, `events_raw` after 13 months), so a pinned past date stops holding the
/// rows a test asserts on once the calendar passes its TTL.
///
/// scripts/ci/journal_processing.py gives each test its own clone of the
/// journal database, so a test's cursor starts at the bottom; within one test
/// the read path skips events older than the cursor's `accepted_at` minus
/// 5 minutes (see [`after_cursor`]).
pub async fn recent_event_day(admin: &mut PgConnection, days_ago: i64) -> DateTime<Utc> {
    let day = (Utc::now() - chrono::Duration::days(days_ago)).date_naive();
    ensure_event_day_partition(admin, day).await;
    day.and_hms_opt(0, 0, 0).expect("midnight").and_utc()
}

/// One minute after the processing cursor's `accepted_at` (on a bottom cursor,
/// `fallback`), with `journal.event` leaves of that day and of the day a
/// minute later: a caller adds a few seconds, which may cross midnight.
///
/// The read path skips records older than the cursor's `accepted_at` minus
/// 5 minutes, so a test that needs its records read whatever ran before it on
/// the same database (a run by hand without the per-test clones) places them
/// here, not at a fixed time of a recent day.
pub async fn after_cursor(admin: &mut PgConnection, fallback: DateTime<Utc>) -> DateTime<Utc> {
    let cursor: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT accepted_at FROM journal.journal_cursor")
            .fetch_one(&mut *admin)
            .await
            .expect("cursor accepted_at");
    let at = cursor.map_or(fallback, |at| at + chrono::Duration::minutes(1));
    ensure_event_day_partition(admin, at.date_naive()).await;
    let next = (at + chrono::Duration::minutes(1)).date_naive();
    if next != at.date_naive() {
        ensure_event_day_partition(admin, next).await;
    }
    at
}

pub async fn insert_fixture_event(
    admin: &mut PgConnection,
    org: Uuid,
    label: &str,
    accepted_at: DateTime<Utc>,
) -> (u64, i64, i32) {
    let project = Uuid::from_u128(0x8000_0000_0000_4000_8000_0000_0000_0001);
    let environment = Uuid::from_u128(0x9000_0000_0000_4000_8000_0000_0000_0001);
    // event_event_id_check: length BETWEEN 16 AND 64 (same padding as E2 insert_event).
    let mut event_id = format!("s4-{label}");
    while event_id.len() < 16 {
        event_id.push('0');
    }
    let event_id: String = event_id.chars().take(64).collect();
    let day = accepted_at.format("%Y-%m-%dT00:00:00Z").to_string();
    let occurred_ms = accepted_at.timestamp_millis();
    let payload = event_payload(&day, occurred_ms);
    let record_bytes = i32::try_from(payload.len() + 120).expect("record_bytes");
    let row = sqlx::query(
        "INSERT INTO journal.event(\
            accepted_at, organization_id, project_id, environment_id, env_kind, source_class, \
            bill_class, event_id, generation, analytic_date, tariff_rules_version, schema_version, \
            cleaner_version, payload_format, batch_index, record_bytes, late, clock_skew, \
            has_business_key, payload\
         ) VALUES (\
            $1,$2,$3,$4,1,1,1,$5,1,($1 AT TIME ZONE 'UTC')::date,1,1,1,1,0,$6,false,false,false,$7\
         ) RETURNING txid::text, seq",
    )
    .bind(accepted_at)
    .bind(org)
    .bind(project)
    .bind(environment)
    .bind(event_id)
    .bind(record_bytes)
    .bind(payload)
    .fetch_one(&mut *admin)
    .await
    .expect("insert event");
    let txid: String = row.get(0);
    let seq: i64 = row.get(1);
    (txid.parse().expect("txid"), seq, record_bytes)
}

/// Restore step of 4-07 S18 replay tests: the cursor back to the bottom, the
/// highwater kept (journal admin here; failover in production, S23).
pub async fn rewind_cursor_to_bottom(admin: &mut PgConnection) {
    sqlx::query("UPDATE journal.journal_cursor SET txid = NULL, seq = NULL, accepted_at = NULL, timestamp_state = 'bottom', certificate_kind = 'bootstrap', closed_h = NULL, prefix_receipt_id = NULL")
        .execute(admin)
        .await
        .expect("rewind to bottom");
}

/// Restore step of 4-07 S18 replay tests: the cursor back to a processed record.
pub async fn rewind_cursor_to(admin: &mut PgConnection, txid: u64, seq: i64, at: DateTime<Utc>) {
    sqlx::query("UPDATE journal.journal_cursor SET txid = $1::text::xid8, seq = $2, accepted_at = $3, timestamp_state = 'known', certificate_kind = 'processed'")
        .bind(txid.to_string())
        .bind(seq)
        .bind(at)
        .execute(admin)
        .await
        .expect("rewind to a record");
}
