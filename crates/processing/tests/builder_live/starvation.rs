//! Review 3-07 B1: the ordinary pass selects only dirty days its marker does
//! not cover, so days built long ago never crowd out a newly closed one, and
//! a day of bots is built once, not on every run.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use super::cp_pg::{CpWorld, seed_kyiv_project};
use super::{builder_client, ensure_clickhouse_schema, worker_client, write_checkpoint};
use chrono::{NaiveDate, TimeZone, Utc};
use metrilark_core::config::{EnvSource, Settings};
use metrilark_processing::mapping::{
    BillClass, CURRENT_MAPPING_V, EnvKind, JournalEvent, SourceClass, map_journal_event,
};
use metrilark_processing::write::{AnalyticsWriter, WriteBatch};
use metrilark_processing::{BuilderCounts, CURRENT_METRICS_V, DayBuilder, LeaderSession};
use serde_json::json;
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

/// More already-built days than one page of the old `LIMIT 64` query.
const BUILT_DAYS: u64 = 65;
/// Leader-lock retries: another live test may hold the processing lock.
const CONTENDED_RETRIES: usize = 20;

struct Scope {
    organization: Uuid,
    project: Uuid,
    environment: Uuid,
}

/// One `events_raw` row of `scope` on `day` with the given device class.
async fn seed_row(scope: &Scope, day: NaiveDate, device_type: &str, txid: u64) {
    let body = serde_json::to_vec(&json!({
        "name": "pageview",
        "occurred_at": Utc.from_utc_datetime(&day.and_hms_opt(9, 0, 0).unwrap()).timestamp_millis(),
        "project_tz": "Europe/Kyiv",
        "day_start": format!("{day}T00:00:00+03:00"),
        "config_version": 4,
        "visitor_id": 42,
        "url": { "host": "example.com", "path": "/" },
        "redacted_rules": {},
        "redacted_keys": {},
        "removed_keys": [],
        "device_type": device_type,
        "properties": {}
    }))
    .expect("payload");
    let event_id = format!("b1-{}-{day}", scope.project);
    let journal = JournalEvent {
        organization_id: scope.organization,
        project_id: scope.project,
        environment_id: scope.environment,
        generation: 1,
        source_class: SourceClass::PublicBrowser,
        event_id: &event_id,
        accepted_at: Utc.from_utc_datetime(&day.and_hms_opt(9, 0, 0).unwrap()),
        analytic_date: day,
        batch_index: 0,
        journal_epoch: 1,
        journal_txid: txid,
        journal_seq: txid as i64,
        schema_version: 1,
        cleaner_version: 2,
        payload_format: 1,
        late: false,
        clock_skew: false,
        has_business_key: false,
        env_kind: EnvKind::Production,
        bill_class: BillClass::Billable,
        payload: &body,
    };
    let mapped = map_journal_event(&journal, CURRENT_MAPPING_V, &BTreeSet::new()).expect("map");
    let mut batch = WriteBatch::default();
    batch.push_raw(mapped.target, mapped.row);
    AnalyticsWriter::new(worker_client())
        .write_batch(&batch)
        .await
        .expect("insert raw");
}

async fn mark_dirty(scope: &Scope, first: NaiveDate, days: u64, txid: u64) {
    worker_client()
        .query(
            "INSERT INTO dirty_days \
             (project_id, environment_id, analytic_date, journal_epoch, journal_txid, journal_seq, inserted_at) \
             SELECT {project:UUID}, {environment:UUID}, toDate({first:String}) + number, \
                    1, {txid:UInt64}, toInt64({txid:UInt64}), now() \
             FROM numbers({days:UInt64})",
        )
        .param("project", scope.project)
        .param("environment", scope.environment)
        .param("first", first.to_string())
        .param("txid", txid)
        .param("days", days)
        .execute()
        .await
        .expect("dirty_days");
}

/// Markers covering `txid`, as an earlier build would have left them.
async fn mark_built(scope: &Scope, first: NaiveDate, days: u64, txid: u64) {
    builder_client()
        .query(
            "INSERT INTO agg_day \
             (organization_id, project_id, environment_id, generation, analytic_date, metrics_v, \
              source_epoch, source_txid, source_seq, built_at, visitors, visits, pageviews, \
              events, server_events, visit_pageviews, bounces, duration_us) \
             SELECT {organization:UUID}, {project:UUID}, {environment:UUID}, 1, \
                    toDate({first:String}) + number, {metrics_v:UInt16}, \
                    1, {txid:UInt64}, toInt64({txid:UInt64}), now(), 1, 1, 1, 1, 0, 1, 1, 0 \
             FROM numbers({days:UInt64})",
        )
        .param("organization", scope.organization)
        .param("project", scope.project)
        .param("environment", scope.environment)
        .param("first", first.to_string())
        .param("metrics_v", CURRENT_METRICS_V)
        .param("txid", txid)
        .param("days", days)
        .execute()
        .await
        .expect("agg_day markers");
}

async fn marker_txid(scope: &Scope, day: NaiveDate) -> Option<u64> {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        source_txid: u64,
        events: u64,
    }
    builder_client()
        .query(
            "SELECT source_txid, events FROM agg_day \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String})",
        )
        .param("project", scope.project)
        .param("environment", scope.environment)
        .param("day", day.to_string())
        .fetch_optional::<Row>()
        .await
        .expect("marker")
        .map(|row| {
            assert!(row.events <= 1, "one seeded event per day");
            row.source_txid
        })
}

/// One run that was not refused the leader lock; fails closed otherwise.
async fn uncontended_run(job: &DayBuilder, at: chrono::DateTime<Utc>) -> BuilderCounts {
    for _ in 0..CONTENDED_RETRIES {
        let counts = job.run_at(at).await.expect("run_at");
        if !counts.leader_contended {
            return counts;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    panic!("processing leader lock held for {CONTENDED_RETRIES} runs");
}

#[tokio::test]
#[ignore = "needs compose ClickHouse + control/journal; scripts/ci.sh --only integration"]
async fn new_closed_day_is_built_past_many_built_days_and_bots_build_once() {
    ensure_clickhouse_schema().await;
    let world = CpWorld::new().await;
    let settings = Settings::load_from(EnvSource::Map(HashMap::from_iter(std::env::vars())))
        .expect("settings");
    let journal =
        metrilark_storage::postgres::lazy_pool(&settings.journal_worker_db, "journal_worker_db")
            .expect("journal worker pool");
    let (organization, project, environment) = seed_kyiv_project(&world.admin).await;
    let scope = Scope {
        organization,
        project,
        environment,
    };
    // An own stream: its checkpoint closes exactly the days of this test.
    let stream = format!("b1-{}", Uuid::new_v4().simple());
    let job = DayBuilder::new(
        builder_client(),
        world.collector_pool().await,
        LeaderSession::new(journal),
        stream.clone(),
    );

    // 65 days built at txid 500, all older than the new days.
    let first = NaiveDate::from_ymd_opt(2026, 7, 1).unwrap();
    mark_dirty(&scope, first, BUILT_DAYS, 400).await;
    mark_built(&scope, first, BUILT_DAYS, 500).await;
    // A newly closed day with a pageview, and a closed day of bots only.
    let bots = NaiveDate::from_ymd_opt(2026, 9, 9).unwrap();
    let fresh = NaiveDate::from_ymd_opt(2026, 9, 10).unwrap();
    seed_row(&scope, bots, "bot", 601).await;
    seed_row(&scope, fresh, "desktop", 602).await;
    mark_dirty(&scope, bots, 1, 601).await;
    mark_dirty(&scope, fresh, 1, 602).await;

    // Kyiv summer (UTC+3): 2026-09-10 ends at 21:00 UTC.
    let closed = Utc.with_ymd_and_hms(2026, 9, 10, 21, 0, 0).unwrap();
    write_checkpoint(&stream, closed, 700, 700).await;

    let first_run = uncontended_run(&job, closed).await;
    assert_eq!(
        first_run.days_built, 2,
        "only the two uncovered closed days build: {first_run:?}"
    );
    assert_eq!(first_run.days_deferred, 0, "{first_run:?}");
    assert_eq!(marker_txid(&scope, fresh).await, Some(700));
    assert_eq!(
        marker_txid(&scope, bots).await,
        Some(700),
        "a day of bots gets a zero marker"
    );
    assert_eq!(marker_txid(&scope, first).await, Some(500), "not rebuilt");

    let second_run = uncontended_run(&job, closed).await;
    assert_eq!(
        (second_run.days_built, second_run.days_deferred),
        (0, 0),
        "covered days, the day of bots included, are not candidates: {second_run:?}"
    );
}
