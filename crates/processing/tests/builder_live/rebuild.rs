//! 3-10 S10d, closed by 4-06 S17: a day rebuilt after a property key's
//! `mapFilter` carries `pageview_visitor_days` equal to raw — visitor-days
//! with a pageview on the page, a custom event there not counted — and no
//! trace of the dropped key.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use super::{builder_client, ensure_clickhouse_schema, worker_client};
use chrono::{NaiveDate, TimeZone, Utc};
use clickhouse::Client;
use metrilark_processing::deletion::ch::MaintClient;
use metrilark_processing::deletion::ch::mutation::{
    MutationStatus, RawTable, drop_property_key, status,
};
use metrilark_processing::mapping::{
    BillClass, CURRENT_MAPPING_V, EnvKind, JournalEvent, SourceClass, map_journal_event,
};
use metrilark_processing::registry::RegistrySnapshot;
use metrilark_processing::write::{AnalyticsWriter, WriteBatch};
use metrilark_processing::{BuildDayRequest, SourceCursor, replace_day};
use serde_json::json;
use std::collections::BTreeSet;
use std::time::Duration;
use uuid::Uuid;

const DAY: (i32, u32, u32) = (2031, 6, 17);
const RAW_PAGE_VISITORS: &str = "SELECT path AS value, toUInt64(uniqExactIf(visitor_id, name = 'pageview')) AS visitors FROM events_raw WHERE project_id = {project:UUID} AND analytic_date = {day:Date} GROUP BY path ORDER BY path";
const BUILT_PAGE_VISITORS: &str = "SELECT value, sum(pageview_visitor_days) AS visitors FROM agg_dim_daily WHERE project_id = {project:UUID} AND analytic_date = {day:Date} AND dimension = 'path' GROUP BY value ORDER BY value";
const KEY_DIMENSIONS: &str = "SELECT count() AS n FROM agg_dim_daily WHERE project_id = {project:UUID} AND analytic_date = {day:Date} AND dimension = 'prop:secret'";

#[derive(Debug, PartialEq, clickhouse::Row, serde::Deserialize)]
struct PageVisitors {
    value: String,
    visitors: u64,
}

fn maint_client() -> MaintClient {
    let password = std::env::var("METRILARK__CLICKHOUSE_MAINT__PASSWORD")
        .or_else(|_| std::env::var("METRILARK_DEV_CLICKHOUSE_MAINT_PASSWORD"))
        .expect("maint ClickHouse password");
    MaintClient::new(
        Client::default()
            .with_url(std::env::var("METRILARK__CLICKHOUSE__URL").expect("url"))
            .with_user("maint")
            .with_password(password)
            .with_database("metrilark"),
    )
}

/// (name, visitor, path) on the day, every one with the key to drop.
async fn seed(project: Uuid, environment: Uuid, day: NaiveDate, events: &[(&str, u64, &str)]) {
    let bodies: Vec<Vec<u8>> = events
        .iter()
        .enumerate()
        .map(|(i, (name, visitor, path))| {
            serde_json::to_vec(&json!({
                "name": name,
                "occurred_at": 1_939_420_800_000_i64 + i as i64,
                "project_tz": "UTC",
                "day_start": format!("{day}T00:00:00Z"),
                "config_version": 4,
                "visitor_id": visitor,
                "url": { "host": "example.com", "path": path },
                "redacted_rules": {},
                "redacted_keys": {},
                "removed_keys": [],
                "device_type": "desktop",
                "properties": { "secret": "s", "ok": "1" }
            }))
            .expect("payload")
        })
        .collect();
    let ids: Vec<String> = (0..events.len())
        .map(|i| format!("s10d-{project}-{i}"))
        .collect();
    let deleted: BTreeSet<&str> = BTreeSet::new();
    let mut batch = WriteBatch::default();
    for (i, body) in bodies.iter().enumerate() {
        let event = JournalEvent {
            organization_id: Uuid::from_u128(0x510d),
            project_id: project,
            environment_id: environment,
            generation: 1,
            source_class: SourceClass::PublicBrowser,
            event_id: &ids[i],
            accepted_at: Utc.with_ymd_and_hms(2031, 6, 17, 12, 0, 0).unwrap()
                + chrono::Duration::seconds(i as i64),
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
            payload: body,
        };
        let mapped = map_journal_event(&event, CURRENT_MAPPING_V, &deleted).expect("map");
        batch.push_raw(mapped.target, mapped.row);
    }
    AnalyticsWriter::new(worker_client())
        .write_batch(&batch)
        .await
        .expect("insert raw");
}

async fn drop_secret(project: Uuid, day: NaiveDate) {
    let maint = maint_client();
    let hash = maint.key_hash("secret").await.expect("hash");
    let mutation = drop_property_key(&maint, RawTable::EventsRaw, day, project, hash)
        .await
        .expect("mapFilter");
    for _ in 0..120 {
        match status(&maint, &mutation).await.expect("status") {
            MutationStatus::Done => return,
            MutationStatus::Running { .. } => tokio::time::sleep(Duration::from_millis(500)).await,
            other => panic!("mapFilter {other:?}"),
        }
    }
    panic!("mapFilter did not finish");
}

async fn raw_page_visitors(client: &Client, project: Uuid, day: NaiveDate) -> Vec<PageVisitors> {
    client
        .query(RAW_PAGE_VISITORS)
        .param("project", project)
        .param("day", day)
        .fetch_all()
        .await
        .expect("raw page visitors")
}

async fn built_page_visitors(client: &Client, project: Uuid, day: NaiveDate) -> Vec<PageVisitors> {
    client
        .query(BUILT_PAGE_VISITORS)
        .param("project", project)
        .param("day", day)
        .fetch_all()
        .await
        .expect("built page visitors")
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn rebuilt_day_pageview_visitor_days_matches_raw() {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Count {
        n: u64,
    }
    ensure_clickhouse_schema().await;
    let day = NaiveDate::from_ymd_opt(DAY.0, DAY.1, DAY.2).unwrap();
    let (project, environment) = (Uuid::new_v4(), Uuid::new_v4());
    seed(
        project,
        environment,
        day,
        &[
            ("pageview", 1, "/pricing"),
            ("pageview", 1, "/pricing"),
            ("signup", 2, "/pricing"),
            ("pageview", 3, "/docs"),
        ],
    )
    .await;
    drop_secret(project, day).await;

    let builder = builder_client();
    replace_day(
        &builder,
        &BuildDayRequest {
            day,
            rebuild: vec![(project, environment)],
            source: SourceCursor {
                epoch: 1,
                txid: 9100,
                seq: 9100,
            },
            registry: RegistrySnapshot::default(),
            invalidate_marker_first: true,
        },
    )
    .await
    .expect("rebuild");

    let raw = raw_page_visitors(&builder, project, day).await;
    let built = built_page_visitors(&builder, project, day).await;
    assert_eq!(
        raw,
        vec![
            PageVisitors {
                value: "/docs".into(),
                visitors: 1
            },
            PageVisitors {
                value: "/pricing".into(),
                visitors: 1
            },
        ],
        "the signup of visitor 2 is not a pageview"
    );
    assert_eq!(built, raw);
    let key_dimensions = builder
        .query(KEY_DIMENSIONS)
        .param("project", project)
        .param("day", day)
        .fetch_one::<Count>()
        .await
        .expect("key dimensions");
    assert_eq!(key_dimensions.n, 0, "the dropped key leaves no dimension");
}
