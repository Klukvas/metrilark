//! 3-13 S1 live ClickHouse checks for quarantine reprocess under user `reprocess`.
//! Registered via `scripts/ci.sh --only integration`.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use chrono::{TimeZone, Utc};
use clickhouse::Client;
use metrilark_core::config::{EnvSource, Settings};
use metrilark_processing::mapping::{
    BillClass, CURRENT_MAPPING_V, EnvKind, JournalEvent, SourceClass, map_journal_event,
    quarantine_row,
};
use metrilark_processing::registry::RegistrySnapshot;
use metrilark_processing::reprocess::{
    REFUSE_LEGACY_JOURNAL_FIELDS, ReprocessCandidate, ReprocessHoldFilter, ReprocessStopAfter,
    apply_reprocess, count_quarantine, plan_reprocess,
};
use metrilark_processing::write::AnalyticsWriter;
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

fn reprocess_client() -> Client {
    let url = env("METRILARK__CLICKHOUSE__URL");
    let database =
        std::env::var("METRILARK__CLICKHOUSE__DATABASE").unwrap_or_else(|_| "metrilark".into());
    let password = env("METRILARK_DEV_CLICKHOUSE_REPROCESS_PASSWORD");
    Client::default()
        .with_url(url)
        .with_user("reprocess")
        .with_password(password)
        .with_database(database)
}

fn worker_client() -> Client {
    let url = env("METRILARK__CLICKHOUSE__URL");
    let database =
        std::env::var("METRILARK__CLICKHOUSE__DATABASE").unwrap_or_else(|_| "metrilark".into());
    let password = std::env::var("METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD")
        .or_else(|_| std::env::var("METRILARK__CLICKHOUSE__PASSWORD"))
        .expect("worker password");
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

fn payload() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "name": "pageview",
        "occurred_at": 1_893_542_400_000_i64,
        "project_tz": "UTC",
        "day_start": "2030-01-02T00:00:00Z",
        "config_version": 4,
        "properties": {"plan": "pro"},
        "redacted_rules": {},
        "redacted_keys": {},
        "removed_keys": [],
        "device_type": "desktop"
    }))
    .expect("payload")
}

fn journal<'a>(event_id: &'a str, seq: i64, body: &'a [u8]) -> JournalEvent<'a> {
    JournalEvent {
        organization_id: Uuid::from_u128(0x4131),
        project_id: Uuid::from_u128(0x4132),
        environment_id: Uuid::from_u128(0x4133),
        generation: 1,
        source_class: SourceClass::PublicBrowser,
        event_id,
        accepted_at: Utc.with_ymd_and_hms(2030, 1, 2, 15, 0, 0).unwrap(),
        analytic_date: chrono::NaiveDate::from_ymd_opt(2030, 1, 2).unwrap(),
        batch_index: 0,
        journal_epoch: 1,
        journal_txid: 7000 + seq as u64,
        journal_seq: seq,
        schema_version: 1,
        cleaner_version: 2,
        payload_format: 1,
        late: false,
        clock_skew: false,
        has_business_key: false,
        env_kind: EnvKind::Production,
        bill_class: BillClass::Billable,
        payload: body,
    }
}

async fn wait_mutations(admin: &Client) {
    for _ in 0..50 {
        #[derive(Debug, clickhouse::Row, serde::Deserialize)]
        struct One {
            n: u64,
        }
        let pending = admin
            .query(
                "SELECT count() AS n FROM system.mutations \
                 WHERE database = currentDatabase() AND table = {table:String} AND is_done = 0",
            )
            .param("table", "quarantine")
            .fetch_one::<One>()
            .await
            .expect("mutations");
        if pending.n == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("quarantine mutations did not finish");
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn reprocess_inserts_raw_dirty_days_and_deletes_quarantine_idempotently() {
    ensure_clickhouse_schema().await;
    let body = payload();
    let event_id = format!("rp-ok-{}", Uuid::new_v4());
    let journal = journal(&event_id, 41, &body);
    let q = quarantine_row(
        &journal,
        CURRENT_MAPPING_V,
        "payload_decode",
        "/properties",
        &BTreeSet::new(),
    )
    .expect("quarantine row");

    // Seed quarantine as worker (reprocess has no INSERT on quarantine).
    let worker = AnalyticsWriter::new(worker_client());
    let mut seed = metrilark_processing::WriteBatch::default();
    seed.quarantine.push(q.clone());
    worker.write_batch(&seed).await.expect("seed quarantine");

    let candidate = ReprocessCandidate::from(q);
    let plan = plan_reprocess(
        &[candidate],
        &RegistrySnapshot::default(),
        &ReprocessHoldFilter::default(),
        Utc::now(),
    )
    .expect("plan");
    assert_eq!(plan.mapped, 1);

    let client = reprocess_client();
    let writer = AnalyticsWriter::new(client.clone());
    let first = apply_reprocess(
        &writer,
        &client,
        &plan,
        ReprocessStopAfter::DeleteQuarantine,
    )
    .await
    .expect("apply");
    assert_eq!(first.mapped, 1);
    assert_eq!(first.deleted_from_quarantine, 1);
    wait_mutations(&admin_client()).await;

    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct One {
        n: u64,
    }
    let admin = admin_client();
    let raw = admin
        .query("SELECT count() AS n FROM events_raw FINAL WHERE event_id = {id:String}")
        .param("id", event_id.as_str())
        .fetch_one::<One>()
        .await
        .expect("raw");
    assert_eq!(raw.n, 1);
    let dirty = admin
        .query(
            "SELECT count() AS n FROM dirty_days \
             WHERE project_id = {p:UUID} AND environment_id = {e:UUID} \
               AND analytic_date = {day:Date}",
        )
        .param("p", Uuid::from_u128(0x4132))
        .param("e", Uuid::from_u128(0x4133))
        .param("day", "2030-01-02")
        .fetch_one::<One>()
        .await
        .expect("dirty");
    assert!(dirty.n >= 1);
    let q_left = admin
        .query("SELECT count() AS n FROM quarantine FINAL WHERE event_id = {id:String}")
        .param("id", event_id.as_str())
        .fetch_one::<One>()
        .await
        .expect("q");
    assert_eq!(q_left.n, 0);

    // Second apply with empty plan (nothing left) — no change.
    let empty = plan_reprocess(
        &[],
        &RegistrySnapshot::default(),
        &ReprocessHoldFilter::default(),
        Utc::now(),
    )
    .unwrap();
    let second = apply_reprocess(
        &writer,
        &client,
        &empty,
        ReprocessStopAfter::DeleteQuarantine,
    )
    .await
    .expect("second");
    assert_eq!(second.mapped, 0);
    let raw2 = admin
        .query("SELECT count() AS n FROM events_raw FINAL WHERE event_id = {id:String}")
        .param("id", event_id.as_str())
        .fetch_one::<One>()
        .await
        .expect("raw2");
    assert_eq!(raw2.n, 1);
    let _ = count_quarantine(&client).await;
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn reprocess_crash_after_insert_then_retry_keeps_final_sum() {
    ensure_clickhouse_schema().await;
    let body = payload();
    let event_id = format!("rp-crash-{}", Uuid::new_v4());
    let journal = journal(&event_id, 42, &body);
    let q = quarantine_row(
        &journal,
        CURRENT_MAPPING_V,
        "payload_decode",
        "/properties",
        &BTreeSet::new(),
    )
    .expect("quarantine row");

    let worker = AnalyticsWriter::new(worker_client());
    let mut seed = metrilark_processing::WriteBatch::default();
    seed.quarantine.push(q.clone());
    worker.write_batch(&seed).await.expect("seed");

    let candidate = ReprocessCandidate::from(q.clone());
    let plan = plan_reprocess(
        &[candidate],
        &RegistrySnapshot::default(),
        &ReprocessHoldFilter::default(),
        Utc::now(),
    )
    .unwrap();

    let client = reprocess_client();
    let writer = AnalyticsWriter::new(client.clone());
    let crashed = apply_reprocess(&writer, &client, &plan, ReprocessStopAfter::AfterInsert)
        .await
        .expect("crash boundary");
    assert_eq!(crashed.deleted_from_quarantine, 0);

    // Quarantine still present; raw already written.
    let admin = admin_client();
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct One {
        n: u64,
    }
    let q_still = admin
        .query("SELECT count() AS n FROM quarantine FINAL WHERE event_id = {id:String}")
        .param("id", event_id.as_str())
        .fetch_one::<One>()
        .await
        .expect("q still");
    assert_eq!(q_still.n, 1);

    // Retry with full delete — FINAL stays 1.
    let retry_candidate = ReprocessCandidate::from(q);
    let plan2 = plan_reprocess(
        &[retry_candidate],
        &RegistrySnapshot::default(),
        &ReprocessHoldFilter::default(),
        Utc::now(),
    )
    .unwrap();
    apply_reprocess(
        &writer,
        &client,
        &plan2,
        ReprocessStopAfter::DeleteQuarantine,
    )
    .await
    .expect("retry");
    wait_mutations(&admin).await;

    let raw = admin
        .query("SELECT count() AS n FROM events_raw FINAL WHERE event_id = {id:String}")
        .param("id", event_id.as_str())
        .fetch_one::<One>()
        .await
        .expect("raw final");
    assert_eq!(raw.n, 1);
}

/// ADR-0006 «Проверка» п. 14: after a mapping fix, reprocess inserts the same
/// g(j) as a direct map of the journal row (identity / ver).
#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn adr0006_check_14_reprocess_matches_direct_mapping() {
    ensure_clickhouse_schema().await;
    let body = payload();
    let event_id = format!("rp-adr14-{}", Uuid::new_v4());
    let journal = journal(&event_id, 43, &body);
    let expected = map_journal_event(&journal, CURRENT_MAPPING_V, &BTreeSet::new()).unwrap();
    let q = quarantine_row(
        &journal,
        CURRENT_MAPPING_V,
        "payload_decode",
        "/properties",
        &BTreeSet::new(),
    )
    .expect("quarantine row");

    let worker = AnalyticsWriter::new(worker_client());
    let mut seed = metrilark_processing::WriteBatch::default();
    seed.quarantine.push(q.clone());
    worker.write_batch(&seed).await.expect("seed");

    let plan = plan_reprocess(
        &[ReprocessCandidate::from(q)],
        &RegistrySnapshot::default(),
        &ReprocessHoldFilter::default(),
        Utc::now(),
    )
    .unwrap();
    assert_eq!(plan.mapped, 1);
    assert_eq!(plan.batch.production[0].event_id, expected.row.event_id);
    assert_eq!(plan.batch.production[0].ver, expected.row.ver);

    let client = reprocess_client();
    let writer = AnalyticsWriter::new(client.clone());
    apply_reprocess(
        &writer,
        &client,
        &plan,
        ReprocessStopAfter::DeleteQuarantine,
    )
    .await
    .expect("reprocess");
    wait_mutations(&admin_client()).await;

    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        event_id: String,
        ver: u64,
    }
    let admin = admin_client();
    let got = admin
        .query("SELECT event_id, ver FROM events_raw FINAL WHERE event_id = {id:String} LIMIT 1")
        .param("id", event_id.as_str())
        .fetch_one::<Row>()
        .await
        .expect("raw row");
    assert_eq!(got.event_id, expected.row.event_id);
    assert_eq!(got.ver, expected.row.ver);
    let _ = REFUSE_LEGACY_JOURNAL_FIELDS;
}
