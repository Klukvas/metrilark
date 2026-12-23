//! E3 live: Query `load_raw_day_totals` (raw_day.ch.sql → RawEvent map →
//! strip_deleted_keys → accepted_before → shared F) equals in-memory `build_day`
//! for the same event set. Registered via `scripts/ci.sh --only integration`.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use clickhouse::Client;
use metrilark_core::config::{EnvSource, Settings};
use metrilark_metrics::DayTotals;
use metrilark_processing::mapping::{
    BillClass, CURRENT_MAPPING_V, EnvKind, JournalEvent, SourceClass, map_journal_event,
};
use metrilark_processing::write::{AnalyticsWriter, WriteBatch};
use metrilark_processing::{DayBuild, SourceCursor, build_day, strip_deleted_keys};
use metrilark_storage::report_ch::{RawTable, ReportEnvironment, load_raw_day_totals};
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

fn query_client() -> Client {
    let settings = Settings::load().expect("settings");
    metrilark_storage::clickhouse::client_with_timeouts_named(
        &settings.clickhouse_query,
        "clickhouse_query",
        None,
    )
    .expect("query_ro client")
}

fn payload(day_start: &str, occurred_ms: i64, visitor: u64, path: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "name": "pageview",
        "occurred_at": occurred_ms,
        "project_tz": "UTC",
        "day_start": day_start,
        "config_version": 4,
        "visitor_id": visitor,
        "url": { "host": "example.com", "path": path },
        "redacted_rules": {},
        "redacted_keys": {},
        "removed_keys": [],
        "device_type": "desktop",
        "properties": { "secret": "x", "ok": "y" }
    }))
    .expect("payload")
}

fn day_totals_from_build(built: &DayBuild) -> DayTotals {
    let agg = built.agg_day.as_ref().expect("agg_day marker");
    DayTotals {
        visitors: agg.visitors,
        visits: agg.visits,
        pageviews: agg.pageviews,
        events: agg.events,
        server_events: agg.server_events,
        visit_pageviews: agg.visit_pageviews,
        bounces: agg.bounces,
        duration_us: agg.duration_us,
    }
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn e3_load_raw_day_totals_equals_build_day() {
    ensure_clickhouse_schema().await;

    let day = NaiveDate::from_ymd_opt(2032, 4, 8).unwrap();
    let day_s = day.to_string();
    let organization = Uuid::from_u128(0x0304_e300);
    let project = Uuid::from_u128(0x0304_e301);
    let environment = Uuid::from_u128(0x0304_e302);
    let generation = 1_u64;

    let t0 = Utc.with_ymd_and_hms(2032, 4, 8, 10, 0, 0).unwrap();
    let t1 = t0 + chrono::Duration::minutes(2);
    let t_cut = t0 + chrono::Duration::minutes(5);
    let t_after = t0 + chrono::Duration::minutes(10);

    let specs: [(DateTime<Utc>, u64, &str, &str); 3] = [
        (t0, 1, "/", "e3-before-a"),
        (t1, 1, "/pricing", "e3-before-b"),
        (t_after, 2, "/late", "e3-after-cut"),
    ];

    let mut batch = WriteBatch::default();
    let deleted_empty: BTreeSet<&str> = BTreeSet::new();
    let mut bodies = Vec::new();
    let mut event_ids = Vec::new();
    for (accepted, visitor, path, id) in &specs {
        bodies.push(payload(
            &format!("{day_s}T00:00:00Z"),
            accepted.timestamp_millis(),
            *visitor,
            path,
        ));
        event_ids.push((*id).to_owned());
    }

    let mut written = Vec::new();
    for (i, (accepted, _, _, _)) in specs.iter().enumerate() {
        let je = JournalEvent {
            organization_id: organization,
            project_id: project,
            environment_id: environment,
            generation,
            source_class: SourceClass::PublicBrowser,
            event_id: &event_ids[i],
            accepted_at: *accepted,
            analytic_date: day,
            batch_index: 0,
            journal_epoch: 1,
            journal_txid: 9000 + i as u64,
            journal_seq: 9000 + i as i64,
            schema_version: 1,
            cleaner_version: 2,
            payload_format: 1,
            late: false,
            clock_skew: false,
            has_business_key: false,
            env_kind: EnvKind::Production,
            bill_class: BillClass::Billable,
            payload: &bodies[i],
        };
        let mapped = map_journal_event(&je, CURRENT_MAPPING_V, &deleted_empty).expect("map");
        written.push(mapped.row.clone());
        batch.push_raw(mapped.target, mapped.row);
    }

    let writer = AnalyticsWriter::new(worker_client());
    writer.write_batch(&batch).await.expect("insert raw");

    let hidden: BTreeSet<&str> = ["secret"].into_iter().collect();
    let accepted_before = Some(t_cut);

    let from_query = load_raw_day_totals(
        &query_client(),
        project,
        ReportEnvironment {
            id: environment,
            raw: RawTable::Production,
        },
        generation,
        day,
        &hidden,
        accepted_before,
    )
    .await
    .expect("load_raw_day_totals");

    let for_f: Vec<_> = written
        .into_iter()
        .map(|row| strip_deleted_keys(row, &hidden))
        .filter(|e| e.accepted_at < t_cut)
        .collect();
    let source = SourceCursor {
        epoch: 0,
        txid: 0,
        seq: 0,
    };
    let built = build_day(&for_f, source, Utc::now());
    let from_f = day_totals_from_build(&built);

    assert_eq!(
        from_query, from_f,
        "Query raw path must match shared F for the same set"
    );
    assert_eq!(from_query.visitors, 1);
    assert_eq!(from_query.visits, 1);
    assert_eq!(from_query.pageviews, 2);
}
