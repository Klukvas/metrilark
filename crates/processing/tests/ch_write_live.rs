//! E3 live ClickHouse checks for 3-02 S3 (RowBinary roundtrip, FINAL idempotency,
//! staging vs production). Registered via `scripts/ci.sh --only integration`.
//!
//! Self-sufficient: applies ClickHouse migrations before inserts so a standalone
//! `scripts/ci.sh --only integration` does not require a prior clickhouse-schema step.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use chrono::{TimeZone, Utc};
use clickhouse::Client;
use metrilark_core::config::{EnvSource, Settings};
use metrilark_processing::checkpoint::{
    CheckpointOrigin, CheckpointRow, IngestCheckpoint, PositionKind,
};
use metrilark_processing::mapping::{
    BillClass, CURRENT_MAPPING_V, DeviceType, EnvKind, JournalEvent, QuarantineRow, RawEvent,
    RawTarget, SourceClass, map_journal_event, quarantine_row, ver,
};
use metrilark_processing::write::{AnalyticsWriter, RawInsertFault, WriteBatch};
use metrilark_processing::{
    LoadedEvent, fetch_overlap_checkpoint, finish_batch_tail, write_raw_lanes_with_bisect,
};
use serde_json::json;
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("missing {name}"))
}

async fn ensure_clickhouse_schema() {
    let settings = Settings::load_from(EnvSource::Map(HashMap::from_iter(std::env::vars())))
        .expect("settings");
    metrilark_storage::clickhouse_migrations::migrate_clickhouse(&settings.clickhouse)
        .await
        .expect("migrate-clickhouse");
}

fn worker_client() -> Client {
    let url = env("METRILARK__CLICKHOUSE__URL");
    let database =
        std::env::var("METRILARK__CLICKHOUSE__DATABASE").unwrap_or_else(|_| "metrilark".into());
    let password = std::env::var("METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD")
        .or_else(|_| std::env::var("METRILARK__CLICKHOUSE__PASSWORD"))
        .expect("worker or migration ClickHouse password");
    Client::default()
        .with_url(url)
        .with_user("worker")
        .with_password(password)
        .with_database(database)
}

fn admin_client() -> Client {
    let url = env("METRILARK__CLICKHOUSE__URL");
    let database =
        std::env::var("METRILARK__CLICKHOUSE__DATABASE").unwrap_or_else(|_| "metrilark".into());
    let user = std::env::var("METRILARK__CLICKHOUSE__USER").unwrap_or_else(|_| "metrilark".into());
    let password = env("METRILARK__CLICKHOUSE__PASSWORD");
    Client::default()
        .with_url(url)
        .with_user(user)
        .with_password(password)
        .with_database(database)
}

fn payload(day_start: &str, occurred_ms: i64) -> Vec<u8> {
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

fn journal<'a>(
    event_id: &'a str,
    seq: i64,
    payload: &'a [u8],
    env_kind: EnvKind,
    bill_class: BillClass,
) -> JournalEvent<'a> {
    JournalEvent {
        organization_id: Uuid::from_u128(0x1111),
        project_id: Uuid::from_u128(0x2222),
        environment_id: Uuid::from_u128(0x3333),
        generation: 1,
        source_class: SourceClass::PublicBrowser,
        event_id,
        accepted_at: Utc.with_ymd_and_hms(2030, 1, 2, 12, 0, 0).unwrap(),
        analytic_date: chrono::NaiveDate::from_ymd_opt(2030, 1, 2).unwrap(),
        batch_index: 0,
        journal_epoch: 1,
        journal_txid: 1000 + seq as u64,
        journal_seq: seq,
        schema_version: 1,
        cleaner_version: 2,
        payload_format: 1,
        late: false,
        clock_skew: false,
        has_business_key: false,
        env_kind,
        bill_class,
        payload,
    }
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn checkpoint_rowbinary_roundtrip_all_tags() {
    ensure_clickhouse_schema().await;
    let writer = AnalyticsWriter::new(worker_client());
    let reader = admin_client();
    let origin = CheckpointOrigin {
        dataset_id: Uuid::new_v4(),
        activation_id: Uuid::new_v4(),
    };
    let written = Utc.with_ymd_and_hms(2030, 1, 2, 12, 0, 1).unwrap();
    let processed = Utc.with_ymd_and_hms(2030, 1, 2, 11, 59, 30).unwrap();
    let stream = format!("e3-{}", origin.dataset_id);

    let cases = [
        IngestCheckpoint::bootstrap_bottom(origin, stream.clone(), 1, processed, written).unwrap(),
        IngestCheckpoint::known(
            origin,
            stream.clone(),
            1,
            (101, 101),
            Utc.with_ymd_and_hms(2030, 1, 2, 11, 58, 0).unwrap(),
            (processed, written),
        )
        .unwrap(),
        IngestCheckpoint::restored_missing(
            origin,
            stream.clone(),
            1,
            (50, 50),
            (processed, written),
        )
        .unwrap(),
    ];

    for checkpoint in &cases {
        writer.insert_checkpoint(checkpoint).await.expect("insert");
    }

    let rows = reader
        .query(
            "SELECT ?fields FROM ingest_checkpoint \
             WHERE dataset_id = {dataset:UUID} AND activation_id = {activation:UUID} \
             AND stream = {stream:String} \
             ORDER BY position_kind",
        )
        .param("dataset", origin.dataset_id)
        .param("activation", origin.activation_id)
        .param("stream", stream.as_str())
        .fetch_all::<CheckpointRow>()
        .await
        .expect("select");
    assert_eq!(rows.len(), 3);
    let kinds: Vec<_> = rows.iter().map(|row| row.position_kind).collect();
    assert_eq!(
        kinds,
        vec![
            PositionKind::BootstrapBottom,
            PositionKind::Known,
            PositionKind::RestoredMissing
        ]
    );
    for row in rows {
        let decoded = row.into_checkpoint(origin).expect("decode");
        match decoded.position_kind {
            PositionKind::BootstrapBottom => {
                assert!(decoded.journal_txid.is_none());
                assert!(decoded.accepted_at.is_none());
            }
            PositionKind::Known => {
                assert_eq!(decoded.journal_seq, Some(101));
                assert!(decoded.accepted_at.is_some());
            }
            PositionKind::RestoredMissing => {
                assert_eq!(decoded.journal_seq, Some(50));
                assert!(decoded.accepted_at.is_none());
            }
        }
    }
}

/// 3-07 S5 regression: the unclean-start plan reads the overlap checkpoint
/// (newest `written_at` − 10 min) from ClickHouse, `position_kind` enum and
/// DateTime64 columns included; `reinterpretAsUInt8` of the enum failed.
#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn overlap_checkpoint_plan_reads_clickhouse_rows() {
    ensure_clickhouse_schema().await;
    let writer = AnalyticsWriter::new(worker_client());
    let origin = CheckpointOrigin {
        dataset_id: Uuid::new_v4(),
        activation_id: Uuid::new_v4(),
    };
    let stream = format!("s5-{}", origin.dataset_id);
    let at = |minute: u32| Utc.with_ymd_and_hms(2030, 1, 3, 12, minute, 0).unwrap();
    let accepted = Utc.with_ymd_and_hms(2030, 1, 3, 11, 0, 0).unwrap();
    let written: [(_, (u64, i64)); 3] = [
        (at(0), (101, 101)),
        (at(5), (102, 102)),
        (at(16), (103, 103)),
    ];
    for (when, position) in written {
        let checkpoint = IngestCheckpoint::known(
            origin,
            stream.clone(),
            1,
            position,
            accepted,
            (when - chrono::Duration::seconds(31), when),
        )
        .unwrap();
        writer.insert_checkpoint(&checkpoint).await.expect("insert");
    }
    let plan = fetch_overlap_checkpoint(&worker_client(), &stream)
        .await
        .expect("overlap checkpoint")
        .expect("a checkpoint 10 min before the newest");
    assert_eq!(plan.position_kind, PositionKind::Known);
    assert_eq!(
        (plan.journal_txid, plan.journal_seq),
        (Some(102), Some(102))
    );
    assert_eq!(plan.accepted_at, Some(accepted));
    assert_eq!(plan.written_at, at(5));
    assert_eq!(plan.processed_until, at(5) - chrono::Duration::seconds(31));
    assert_eq!(
        (plan.dataset_id, plan.activation_id, plan.journal_epoch),
        (origin.dataset_id, origin.activation_id, 1)
    );
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn repeated_raw_insert_keeps_final_set() {
    ensure_clickhouse_schema().await;
    let writer = AnalyticsWriter::new(worker_client());
    let reader = admin_client();
    let body = payload("2030-01-02T00:00:00Z", 1_893_542_400_000);
    let event_id = format!("final-{}", Uuid::new_v4());
    let event = journal(
        &event_id,
        77,
        &body,
        EnvKind::Production,
        BillClass::Billable,
    );
    let mapped = map_journal_event(&event, CURRENT_MAPPING_V, &BTreeSet::new()).unwrap();
    assert_eq!(mapped.target, RawTarget::Production);
    assert_eq!(mapped.row.ver, ver(77));

    let mut batch = WriteBatch::default();
    batch.push_raw(mapped.target, mapped.row.clone());
    writer.write_batch(&batch).await.expect("first insert");
    writer.write_batch(&batch).await.expect("second insert");

    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct CountRow {
        n: u64,
        ver: u64,
    }
    let rows = reader
        .query(
            "SELECT count() AS n, any(ver) AS ver FROM events_raw FINAL \
             WHERE event_id = {event:String}",
        )
        .param("event", event_id.as_str())
        .fetch_all::<CountRow>()
        .await
        .expect("final count");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].n, 1);
    assert_eq!(rows[0].ver, ver(77));
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn staging_and_quarantine_paths() {
    ensure_clickhouse_schema().await;
    let writer = AnalyticsWriter::new(worker_client());
    let reader = admin_client();
    let body = payload("2030-01-02T00:00:00Z", 1_893_542_400_000);
    let staging_id = format!("stg-{}", Uuid::new_v4());
    let quarantine_id = format!("q-{}", Uuid::new_v4());

    let staging_event = journal(
        &staging_id,
        88,
        &body,
        EnvKind::Staging,
        BillClass::Billable,
    );
    let mapped = map_journal_event(&staging_event, CURRENT_MAPPING_V, &BTreeSet::new()).unwrap();
    assert_eq!(mapped.target, RawTarget::Staging);

    let q_event = journal(
        &quarantine_id,
        89,
        &body,
        EnvKind::Production,
        BillClass::Billable,
    );
    let quarantine = quarantine_row(
        &q_event,
        CURRENT_MAPPING_V,
        "TYPE_MISMATCH",
        "/properties/plan",
        &BTreeSet::new(),
    )
    .unwrap();
    assert!(!quarantine.payload.contains("exception"));

    let mut batch = WriteBatch::default();
    batch.push_raw(mapped.target, mapped.row);
    batch.quarantine.push(quarantine);
    writer.write_batch(&batch).await.expect("write");

    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct One {
        n: u64,
    }
    let staging = reader
        .query("SELECT count() AS n FROM events_raw_staging FINAL WHERE event_id = {event:String}")
        .param("event", staging_id.as_str())
        .fetch_one::<One>()
        .await
        .expect("staging");
    assert_eq!(staging.n, 1);

    let production = reader
        .query("SELECT count() AS n FROM events_raw FINAL WHERE event_id = {event:String}")
        .param("event", staging_id.as_str())
        .fetch_one::<One>()
        .await
        .expect("production");
    assert_eq!(production.n, 0);

    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Q {
        error_code: String,
        field_path: String,
        payload: String,
    }
    let q = reader
        .query(
            "SELECT error_code, field_path, payload FROM quarantine FINAL \
             WHERE event_id = {event:String}",
        )
        .param("event", quarantine_id.as_str())
        .fetch_one::<Q>()
        .await
        .expect("quarantine");
    assert_eq!(q.error_code, "TYPE_MISMATCH");
    assert_eq!(q.field_path, "/properties/plan");
    assert!(!q.payload.to_ascii_lowercase().contains("exception"));
}

fn loaded_from(journal: &JournalEvent<'_>, record_bytes: u32) -> LoadedEvent {
    LoadedEvent {
        organization_id: journal.organization_id,
        project_id: journal.project_id,
        environment_id: journal.environment_id,
        generation: journal.generation,
        source_class: journal.source_class,
        event_id: journal.event_id.to_owned(),
        accepted_at: journal.accepted_at,
        analytic_date: journal.analytic_date,
        batch_index: journal.batch_index,
        journal_epoch: journal.journal_epoch,
        journal_txid: journal.journal_txid,
        journal_seq: journal.journal_seq,
        schema_version: journal.schema_version,
        cleaner_version: journal.cleaner_version,
        payload_format: journal.payload_format,
        late: journal.late,
        clock_skew: journal.clock_skew,
        has_business_key: journal.has_business_key,
        env_kind: journal.env_kind,
        bill_class: journal.bill_class,
        record_bytes,
        payload: journal.payload.to_vec(),
    }
}

/// E5: deterministic fault on one row → bisect quarantines only that row; others stay in raw.
#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn bisect_isolates_faulted_row_into_quarantine() {
    ensure_clickhouse_schema().await;
    let body = payload("2030-01-02T00:00:00Z", 1_893_542_400_000);
    let ok_a = format!("bisect-ok-a-{}", Uuid::new_v4());
    let bad = format!("bisect-bad-{}", Uuid::new_v4());
    let ok_b = format!("bisect-ok-b-{}", Uuid::new_v4());
    let journals = [
        journal(&ok_a, 201, &body, EnvKind::Production, BillClass::Billable),
        journal(&bad, 202, &body, EnvKind::Production, BillClass::Billable),
        journal(&ok_b, 203, &body, EnvKind::Production, BillClass::Billable),
    ];
    let events: Vec<_> = journals
        .iter()
        .map(|j| loaded_from(j, (body.len() + 120) as u32))
        .collect();
    let rows: Vec<_> = journals
        .iter()
        .map(|j| {
            map_journal_event(j, CURRENT_MAPPING_V, &BTreeSet::new())
                .expect("map")
                .row
        })
        .collect();
    let writer = AnalyticsWriter::new(worker_client()).with_raw_fault(RawInsertFault {
        event_ids: BTreeSet::from([bad.clone()]),
        code: "TYPE_MISMATCH".into(),
    });
    let mut batch = WriteBatch::default();
    for row in &rows {
        batch.production.push(row.clone());
    }
    write_raw_lanes_with_bisect(
        &writer,
        &mut batch,
        &events,
        &[],
        &metrilark_processing::RegistrySnapshot::default(),
    )
    .await
    .expect("bisect lanes");
    assert!(batch.production.is_empty());
    assert_eq!(batch.quarantine.len(), 1);
    assert_eq!(batch.quarantine[0].event_id, bad);
    assert_eq!(batch.quarantine[0].error_code, "TYPE_MISMATCH");
    finish_batch_tail(
        &writer,
        &batch,
        metrilark_processing::WriteStopAfter::BeforeCheckpoint,
    )
    .await
    .expect("quarantine insert");

    let reader = admin_client();
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct One {
        n: u64,
    }
    let bad_raw = reader
        .query("SELECT count() AS n FROM events_raw WHERE event_id = {event:String}")
        .param("event", bad.as_str())
        .fetch_one::<One>()
        .await
        .expect("bad raw")
        .n;
    assert_eq!(bad_raw, 0);
    let q = reader
        .query("SELECT count() AS n FROM quarantine WHERE event_id = {event:String}")
        .param("event", bad.as_str())
        .fetch_one::<One>()
        .await
        .expect("quarantine")
        .n;
    assert_eq!(q, 1);
    for id in [&ok_a, &ok_b] {
        let n = reader
            .query("SELECT count() AS n FROM events_raw WHERE event_id = {event:String}")
            .param("event", id.as_str())
            .fetch_one::<One>()
            .await
            .expect("ok raw")
            .n;
        assert_eq!(n, 1, "{id}");
    }
}

// Silence unused-import warnings when the ignored tests are not compiled in some profiles.
#[allow(dead_code)]
fn _touch_types(_: RawEvent, _: QuarantineRow, _: DeviceType) {}
