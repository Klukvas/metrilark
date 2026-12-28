//! ADR-0011 on a real ClickHouse: the columns of `0006_engagement` travel
//! from the worker's INSERT through `events_raw FINAL` and the builder's
//! scratch tables into `agg_dim_daily`, and the signals reach no other table.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use super::{builder_client, ensure_clickhouse_schema, worker_client};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use metrilark_processing::mapping::{
    BillClass, CURRENT_MAPPING_V, EnvKind, JournalEvent, SourceClass, map_journal_event,
};
use metrilark_processing::registry::RegistrySnapshot;
use metrilark_processing::write::{AnalyticsWriter, WriteBatch};
use metrilark_processing::{BuildDayRequest, SourceCursor, replace_day};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

const PATHS: &str = "SELECT value, sum(pageviews) AS pageviews, sum(engaged_ms) AS engaged_ms, sum(engaged_pageviews) AS engaged_pageviews FROM agg_dim_daily WHERE project_id = {project:UUID} AND analytic_date = {day:Date} AND dimension = 'path' GROUP BY value ORDER BY value";
const TOTALS: &str = "SELECT visitors, visits, pageviews, events, bounces, duration_us FROM agg_day WHERE project_id = {project:UUID} AND analytic_date = {day:Date}";

const REPORTS_WITH_IDENTITY: &str = "SELECT count() AS reports, countIf(visitor_id IS NOT NULL OR browser != '' OR os != '' OR device_type != 'unknown') AS with_identity FROM events_raw FINAL WHERE project_id = {project:UUID} AND pageview_id != ''";

#[derive(Debug, PartialEq, clickhouse::Row, serde::Deserialize)]
struct Reports {
    reports: u64,
    with_identity: u64,
}

#[derive(Debug, PartialEq, clickhouse::Row, serde::Deserialize)]
struct PathCell {
    value: String,
    pageviews: u64,
    engaged_ms: u64,
    engaged_pageviews: u64,
}

#[derive(Debug, PartialEq, clickhouse::Row, serde::Deserialize)]
struct Totals {
    visitors: u64,
    visits: u64,
    pageviews: u64,
    events: u64,
    bounces: u64,
    duration_us: u64,
}

fn noon() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2031, 7, 9, 12, 0, 0).unwrap()
}

fn pageview(path: &str) -> Value {
    json!({ "name": "pageview", "url": { "host": "example.com", "path": path } })
}

fn signal(pageview_id: &str, engaged_ms: u32) -> Value {
    json!({ "name": "engagement", "pageview_id": pageview_id, "engaged_ms": engaged_ms })
}

/// (event id, seconds after noon, the fields that make the event).
async fn write(project: Uuid, environment: Uuid, day: NaiveDate, rows: &[(String, i64, Value)]) {
    let mut batch = WriteBatch::default();
    for (seq, (event_id, seconds, fields)) in rows.iter().enumerate() {
        let accepted_at = noon() + Duration::seconds(*seconds);
        let mut body = json!({
            "occurred_at": accepted_at.timestamp_millis(),
            "project_tz": "UTC",
            "day_start": format!("{day}T00:00:00Z"),
            "config_version": 4,
            "visitor_id": 1,
            "redacted_rules": {},
            "redacted_keys": {},
            "removed_keys": [],
            "device_type": "desktop",
            "properties": {}
        });
        body.as_object_mut()
            .expect("object")
            .extend(fields.as_object().expect("fields").clone());
        let payload = serde_json::to_vec(&body).expect("payload");
        let event = JournalEvent {
            organization_id: Uuid::from_u128(0x0011),
            project_id: project,
            environment_id: environment,
            generation: 1,
            source_class: SourceClass::PublicBrowser,
            event_id,
            accepted_at,
            analytic_date: day,
            batch_index: 0,
            journal_epoch: 1,
            journal_txid: 9200 + seq as u64,
            journal_seq: 9200 + seq as i64,
            schema_version: 1,
            cleaner_version: 2,
            payload_format: 1,
            late: false,
            clock_skew: false,
            has_business_key: false,
            env_kind: EnvKind::Production,
            bill_class: if fields["pageview_id"].is_string() {
                BillClass::Diagnostic
            } else {
                BillClass::Billable
            },
            payload: &payload,
        };
        let mapped = map_journal_event(&event, CURRENT_MAPPING_V, &BTreeSet::new()).expect("map");
        batch.push_raw(mapped.target, mapped.row);
    }
    AnalyticsWriter::new(worker_client())
        .write_batch(&batch)
        .await
        .expect("insert raw");
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn a_built_day_stores_engaged_time_by_path_and_no_other_trace_of_signals() {
    ensure_clickhouse_schema().await;
    let day = noon().date_naive();
    let (project, environment) = (Uuid::new_v4(), Uuid::new_v4());
    let id = |n: u32| format!("engagement-{project}-{n}");
    let rows = [
        (id(1), 0, pageview("/")),
        (id(2), 30, signal(&id(1), 30_000)),
        (id(3), 45, signal(&id(1), 45_000)),
        (id(4), 46, signal(&id(1), 15_000)),
        (id(5), 60, pageview("/docs")),
        (id(6), 2_400, signal("engagement-no-such-pageview", 99_000)),
    ];
    write(project, environment, day, &rows).await;
    // The packet once more, as after a crash before the journal commit.
    write(project, environment, day, &rows).await;

    let builder = builder_client();
    replace_day(
        &builder,
        &BuildDayRequest {
            day,
            rebuild: vec![(project, environment)],
            source: SourceCursor {
                epoch: 1,
                txid: 9300,
                seq: 9300,
            },
            registry: RegistrySnapshot::default(),
            invalidate_marker_first: true,
        },
    )
    .await
    .expect("build");

    let stored = builder
        .query(REPORTS_WITH_IDENTITY)
        .param("project", project)
        .fetch_one::<Reports>()
        .await
        .expect("stored reports");
    assert_eq!(
        stored,
        Reports {
            reports: 4,
            with_identity: 0,
        }
    );

    let paths = builder
        .query(PATHS)
        .param("project", project)
        .param("day", day)
        .fetch_all::<PathCell>()
        .await
        .expect("path cells");
    let cell = |value: &str, engaged_ms, engaged_pageviews| PathCell {
        value: value.into(),
        pageviews: 1,
        engaged_ms,
        engaged_pageviews,
    };
    assert_eq!(paths, [cell("/", 45_000, 1), cell("/docs", 0, 0)]);
    let totals = builder
        .query(TOTALS)
        .param("project", project)
        .param("day", day)
        .fetch_one::<Totals>()
        .await
        .expect("agg_day");
    assert_eq!(
        totals,
        Totals {
            visitors: 1,
            visits: 1,
            pageviews: 2,
            events: 0,
            bounces: 0,
            duration_us: 60_000_000,
        }
    );
}
