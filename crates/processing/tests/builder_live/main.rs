//! E7 live analytics day builder checks (3-02 S7 / S7-F).
//! Registered via `scripts/ci.sh --only integration` (+ clickhouse-schema ACL).
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod cp_pg;
mod engagement;
mod rebuild;
mod starvation;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use clickhouse::Client;
use cp_pg::{CpWorld, seed_kyiv_project};
use metrilark_core::config::{EnvSource, Settings};
use metrilark_processing::mapping::{
    BillClass, CURRENT_MAPPING_V, EnvKind, JournalEvent, SourceClass, map_journal_event,
};
use metrilark_processing::registry::RegistrySnapshot;
use metrilark_processing::write::{AnalyticsWriter, WriteBatch};
use metrilark_processing::{
    BuildDayRequest, DayBuilder, LeaderSession, ProjectDay, SourceCursor,
    invalidate_agg_day_markers, replace_day, smoke_builder_no_raw_delete,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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

fn builder_client() -> Client {
    let url = env("METRILARK__CLICKHOUSE__URL");
    let database =
        std::env::var("METRILARK__CLICKHOUSE__DATABASE").unwrap_or_else(|_| "metrilark".into());
    let password = std::env::var("METRILARK__CLICKHOUSE_BUILDER__PASSWORD")
        .or_else(|_| std::env::var("METRILARK_DEV_CLICKHOUSE_BUILDER_PASSWORD"))
        .expect("builder ClickHouse password");
    Client::default()
        .with_url(url)
        .with_user("builder")
        .with_password(password)
        .with_database(database)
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

fn payload(day_start: &str, occurred_ms: i64, properties: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "name": "pageview",
        "occurred_at": occurred_ms,
        "project_tz": "UTC",
        "day_start": day_start,
        "config_version": 4,
        "visitor_id": 42,
        "url": { "host": "example.com", "path": "/" },
        "redacted_rules": {},
        "redacted_keys": {},
        "removed_keys": [],
        "device_type": "desktop",
        "properties": properties
    }))
    .expect("payload")
}

fn empty_registry() -> RegistrySnapshot {
    RegistrySnapshot::default()
}

#[allow(clippy::too_many_arguments)]
async fn seed_pageviews(
    writer: &AnalyticsWriter,
    organization: Uuid,
    project: Uuid,
    environment: Uuid,
    generation: u64,
    day: NaiveDate,
    n: usize,
    props: serde_json::Value,
) {
    let day_s = day.to_string();
    let mut batch = WriteBatch::default();
    let deleted: BTreeSet<&str> = BTreeSet::new();
    let mut bodies = Vec::new();
    for i in 0..n {
        bodies.push(payload(
            &format!("{day_s}T00:00:00Z"),
            1_893_888_000_000 + i as i64,
            props.clone(),
        ));
    }
    let event_ids: Vec<_> = (0..n)
        .map(|i| format!("e7f-{project}-{generation}-{i}"))
        .collect();
    for i in 0..n {
        let je = JournalEvent {
            organization_id: organization,
            project_id: project,
            environment_id: environment,
            generation,
            source_class: SourceClass::PublicBrowser,
            event_id: &event_ids[i],
            accepted_at: Utc.with_ymd_and_hms(2031, 3, 4, 12, 0, 0).unwrap()
                + chrono::Duration::seconds(i as i64),
            analytic_date: day,
            batch_index: 0,
            journal_epoch: 1,
            journal_txid: 5000 + i as u64,
            journal_seq: 5000 + i as i64,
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
        let mapped = map_journal_event(&je, CURRENT_MAPPING_V, &deleted).expect("map");
        batch.push_raw(mapped.target, mapped.row);
    }
    writer.write_batch(&batch).await.expect("insert raw");
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn e7_builder_lacks_alter_delete_on_raw() {
    ensure_clickhouse_schema().await;
    smoke_builder_no_raw_delete(&builder_client())
        .await
        .expect("builder must not ALTER DELETE raw");
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn e7_day_builds_when_closed_and_dirty() {
    ensure_clickhouse_schema().await;
    let day = NaiveDate::from_ymd_opt(2031, 3, 4).unwrap();
    let day_s = day.to_string();
    let project = Uuid::from_u128(0xe7_01);
    let environment = Uuid::from_u128(0xe7_02);
    let organization = Uuid::from_u128(0xe7_00);
    let writer = AnalyticsWriter::new(worker_client());
    let builder = builder_client();

    seed_pageviews(
        &writer,
        organization,
        project,
        environment,
        1,
        day,
        3,
        json!({"plan": "pro"}),
    )
    .await;

    worker_client()
        .query(
            "INSERT INTO dirty_days \
             (project_id, environment_id, analytic_date, journal_epoch, journal_txid, journal_seq, inserted_at) \
             VALUES ({project:UUID}, {environment:UUID}, toDate({day:String}), 1, 6000, 6000, now())",
        )
        .param("project", project)
        .param("environment", environment)
        .param("day", day_s.as_str())
        .execute()
        .await
        .expect("dirty_days");

    let req = BuildDayRequest {
        day,
        rebuild: vec![(project, environment)],
        source: SourceCursor {
            epoch: 1,
            txid: 6000,
            seq: 6000,
        },
        registry: empty_registry(),
        invalidate_marker_first: false,
    };
    replace_day(&builder, &req).await.expect("replace_day");

    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Agg {
        pageviews: u64,
        visits: u64,
        visitors: u64,
        source_txid: u64,
        metrics_v: u16,
    }
    let row = builder
        .query(
            "SELECT pageviews, visits, visitors, source_txid, metrics_v FROM agg_day \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String}) LIMIT 1",
        )
        .param("project", project)
        .param("environment", environment)
        .param("day", day_s.as_str())
        .fetch_one::<Agg>()
        .await
        .expect("agg_day marker");
    assert_eq!(row.pageviews, 3);
    assert_eq!(row.visits, 1);
    assert_eq!(row.visitors, 1);
    assert_eq!(row.source_txid, 6000);
    assert_eq!(row.metrics_v, 1);

    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Cnt {
        c: u64,
    }
    let visits = builder
        .query(
            "SELECT count() AS c FROM visits \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String})",
        )
        .param("project", project)
        .param("environment", environment)
        .param("day", day_s.as_str())
        .fetch_one::<Cnt>()
        .await
        .expect("visits");
    assert_eq!(visits.c, 1);

    let dims = builder
        .query(
            "SELECT count() AS c FROM agg_dim_daily \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String})",
        )
        .param("project", project)
        .param("environment", environment)
        .param("day", day_s.as_str())
        .fetch_one::<Cnt>()
        .await
        .expect("dims");
    assert!(dims.c > 0);

    let buckets = builder
        .query(
            "SELECT count() AS c FROM agg_15m \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String})",
        )
        .param("project", project)
        .param("environment", environment)
        .param("day", day_s.as_str())
        .fetch_one::<Cnt>()
        .await
        .expect("15m");
    assert!(buckets.c > 0);

    // Idempotent rebuild: same rows.
    replace_day(&builder, &req).await.expect("rebuild");
    let row2 = builder
        .query(
            "SELECT pageviews, visits, visitors, source_txid, metrics_v FROM agg_day \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String}) LIMIT 1",
        )
        .param("project", project)
        .param("environment", environment)
        .param("day", day_s.as_str())
        .fetch_one::<Agg>()
        .await
        .expect("agg_day after rebuild");
    assert_eq!(row2.pageviews, row.pageviews);
    assert_eq!(row2.visits, row.visits);
    assert_eq!(row2.visitors, row.visitors);
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn e7f_deleted_key_and_generation_excluded() {
    ensure_clickhouse_schema().await;
    let day = NaiveDate::from_ymd_opt(2031, 4, 5).unwrap();
    let day_s = day.to_string();
    let project = Uuid::from_u128(0xe7_f1);
    let environment = Uuid::from_u128(0xe7_f2);
    let organization = Uuid::from_u128(0xe7_f0);
    let writer = AnalyticsWriter::new(worker_client());
    let builder = builder_client();

    // Live generation 2 with secret+ok props; stale generation 1 must be dropped.
    seed_pageviews(
        &writer,
        organization,
        project,
        environment,
        1,
        day,
        2,
        json!({"secret": "x", "ok": "1"}),
    )
    .await;
    seed_pageviews(
        &writer,
        organization,
        project,
        environment,
        2,
        day,
        2,
        json!({"secret": "y", "ok": "2"}),
    )
    .await;

    let mut deleted_keys = BTreeMap::new();
    deleted_keys.insert(project, ["secret".to_string()].into_iter().collect());
    let mut projects = HashMap::new();
    projects.insert(project, 1u64); // drop generation <= 1
    let registry = RegistrySnapshot {
        registry_seq: 1,
        projects,
        organizations: HashSet::new(),
        deleted_keys,
        known_projects: HashSet::from([project]),
        project_organizations: HashMap::new(),
        fetched_at: None,
    };

    replace_day(
        &builder,
        &BuildDayRequest {
            day,
            rebuild: vec![(project, environment)],
            source: SourceCursor {
                epoch: 1,
                txid: 7000,
                seq: 7000,
            },
            registry,
            invalidate_marker_first: false,
        },
    )
    .await
    .expect("replace_day with registry");

    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Agg {
        pageviews: u64,
        visits: u64,
    }
    let agg = builder
        .query(
            "SELECT pageviews, visits FROM agg_day \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String}) LIMIT 1",
        )
        .param("project", project)
        .param("environment", environment)
        .param("day", day_s.as_str())
        .fetch_one::<Agg>()
        .await
        .expect("agg_day");
    // Only generation 2 (2 pageviews) remains.
    assert_eq!(agg.pageviews, 2);
    assert_eq!(agg.visits, 1);

    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Dim {
        dimension: String,
        pageviews: u64,
    }
    let props: Vec<Dim> = builder
        .query(
            "SELECT dimension, pageviews FROM agg_dim_daily \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String}) \
               AND startsWith(dimension, {prefix:String})",
        )
        .param("project", project)
        .param("environment", environment)
        .param("day", day_s.as_str())
        .param("prefix", "prop:")
        .fetch_all::<Dim>()
        .await
        .expect("prop dims");
    assert!(
        props.iter().all(|r| r.dimension != "prop:secret"),
        "deleted key must not appear in calc: {props:?}"
    );
    assert!(
        props
            .iter()
            .any(|r| r.dimension == "prop:ok" && r.pageviews == 2),
        "kept key must remain: {props:?}"
    );
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn e7_marker_cleared_before_rebuild_then_idempotent() {
    // M2: step 1 clears the marker so a mid-REPLACE crash leaves the day unmarked;
    // the next pass rebuilds to the same rows.
    ensure_clickhouse_schema().await;
    let day = NaiveDate::from_ymd_opt(2031, 5, 6).unwrap();
    let day_s = day.to_string();
    let project = Uuid::from_u128(0xe7_02_01);
    let environment = Uuid::from_u128(0xe7_02_02);
    let organization = Uuid::from_u128(0xe7_02_00);
    let writer = AnalyticsWriter::new(worker_client());
    let builder = builder_client();

    seed_pageviews(
        &writer,
        organization,
        project,
        environment,
        1,
        day,
        4,
        json!({"plan": "pro"}),
    )
    .await;

    let req = BuildDayRequest {
        day,
        rebuild: vec![(project, environment)],
        source: SourceCursor {
            epoch: 1,
            txid: 8000,
            seq: 8000,
        },
        registry: empty_registry(),
        invalidate_marker_first: false,
    };
    replace_day(&builder, &req).await.expect("initial build");

    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Agg {
        pageviews: u64,
        visits: u64,
    }
    let before = builder
        .query(
            "SELECT pageviews, visits FROM agg_day \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String}) LIMIT 1",
        )
        .param("project", project)
        .param("environment", environment)
        .param("day", day_s.as_str())
        .fetch_one::<Agg>()
        .await
        .expect("marker before");

    invalidate_agg_day_markers(&builder, day, &[(project, environment)], &empty_registry())
        .await
        .expect("step 1");

    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Cnt {
        c: u64,
    }
    let markers = builder
        .query(
            "SELECT count() AS c FROM agg_day \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String})",
        )
        .param("project", project)
        .param("environment", environment)
        .param("day", day_s.as_str())
        .fetch_one::<Cnt>()
        .await
        .expect("marker count");
    assert_eq!(markers.c, 0, "crash window must leave day unmarked");

    let mut rebuild = req.clone();
    rebuild.invalidate_marker_first = true;
    replace_day(&builder, &rebuild)
        .await
        .expect("rebuild after crash");
    let after = builder
        .query(
            "SELECT pageviews, visits FROM agg_day \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String}) LIMIT 1",
        )
        .param("project", project)
        .param("environment", environment)
        .param("day", day_s.as_str())
        .fetch_one::<Agg>()
        .await
        .expect("marker after");
    assert_eq!(after.pageviews, before.pageviews);
    assert_eq!(after.visits, before.visits);
}

async fn write_checkpoint(stream: &str, processed_until: DateTime<Utc>, txid: u64, seq: i64) {
    // clickhouse-rs DateTime params omit fractional seconds; DateTime64(6) needs them.
    let until = processed_until.format("%Y-%m-%d %H:%M:%S%.6f").to_string();
    let dataset = Uuid::parse_str("00000000-0000-4000-8000-00000000e701").unwrap();
    let activation = Uuid::parse_str("00000000-0000-4000-8000-00000000e702").unwrap();
    worker_client()
        .query(
            "INSERT INTO ingest_checkpoint \
             (dataset_id, activation_id, stream, journal_epoch, position_kind, \
              journal_txid, journal_seq, accepted_at, processed_until, written_at) \
             VALUES \
             ({dataset:UUID}, {activation:UUID}, \
              {stream:String}, 1, {position_kind:String}, {txid:UInt64}, {seq:Int64}, \
              toDateTime64({until:String}, 6, {tz:String}), \
              toDateTime64({until:String}, 6, {tz:String}), now64(6))",
        )
        .param("dataset", dataset)
        .param("activation", activation)
        .param("stream", stream)
        .param("position_kind", "known")
        .param("txid", txid)
        .param("seq", seq)
        .param("until", until.as_str())
        .param("tz", "UTC")
        .execute()
        .await
        .expect("checkpoint");
}

#[tokio::test]
#[ignore = "needs compose ClickHouse + control/journal; scripts/ci.sh --only integration"]
async fn e7_day_builder_run_at_closed_dirty_unclosed_and_pause() {
    // M4: DayBuilder::run_at with processed_until, closed→build, unclosed→skip, pause→no-op.
    ensure_clickhouse_schema().await;
    let world = CpWorld::new().await;
    let settings = Settings::load_from(EnvSource::Map(HashMap::from_iter(std::env::vars())))
        .expect("settings");
    let collector = world.collector_pool().await;
    let journal =
        metrilark_storage::postgres::lazy_pool(&settings.journal_worker_db, "journal_worker_db")
            .expect("journal worker pool");
    let (organization, project, environment) = seed_kyiv_project(&world.admin).await;
    // Within raw TTL (13m); later builder_live dirty dates (2031-*) are past
    // the checkpoint and never candidates.
    let day = NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
    let day_s = day.to_string();
    let stream = settings.processing.stream.clone();
    let writer = AnalyticsWriter::new(worker_client());
    let job = DayBuilder::new(
        builder_client(),
        collector,
        LeaderSession::new(journal),
        stream.clone(),
    );

    seed_pageviews(
        &writer,
        organization,
        project,
        environment,
        1,
        day,
        2,
        json!({}),
    )
    .await;
    worker_client()
        .query(
            "INSERT INTO dirty_days \
             (project_id, environment_id, analytic_date, journal_epoch, journal_txid, journal_seq, inserted_at) \
             VALUES ({project:UUID}, {environment:UUID}, toDate({day:String}), 1, 9000, 9000, now())",
        )
        .param("project", project)
        .param("environment", environment)
        .param("day", day_s.as_str())
        .execute()
        .await
        .expect("dirty");

    // Kyiv winter (UTC+2): 2026-11-11 ends at 22:00 UTC.
    let closed_until = Utc.with_ymd_and_hms(2026, 11, 11, 22, 0, 0).unwrap();
    write_checkpoint(&stream, closed_until, 9000, 9000).await;

    let built = job.run_at(closed_until).await.expect("run_at closed");
    assert!(
        built.days_built >= 1 || built.leader_contended,
        "closed dirty day should build (or lose leader): {built:?}"
    );
    if built.days_built >= 1 {
        #[derive(Debug, clickhouse::Row, serde::Deserialize)]
        struct Cnt {
            c: u64,
        }
        let markers = builder_client()
            .query(
                "SELECT count() AS c FROM agg_day \
                 WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
                   AND analytic_date = toDate({day:String})",
            )
            .param("project", project)
            .param("environment", environment)
            .param("day", day_s.as_str())
            .fetch_one::<Cnt>()
            .await
            .expect("marker");
        assert_eq!(markers.c, 1);
    }

    // Unclosed: watermark before end of day → skip.
    let open_until = Utc.with_ymd_and_hms(2026, 11, 11, 12, 0, 0).unwrap();
    write_checkpoint(&stream, open_until, 9001, 9001).await;
    worker_client()
        .query(
            "INSERT INTO dirty_days \
             (project_id, environment_id, analytic_date, journal_epoch, journal_txid, journal_seq, inserted_at) \
             VALUES ({project:UUID}, {environment:UUID}, toDate({day:String}), 1, 9001, 9001, now())",
        )
        .param("project", project)
        .param("environment", environment)
        .param("day", day_s.as_str())
        .execute()
        .await
        .expect("dirty open");
    let skipped = job.run_at(open_until).await.expect("run_at open");
    assert_eq!(skipped.days_built, 0);
    assert!(skipped.days_skipped >= 1 || skipped.leader_contended);

    // Pause deletion_runner → no-op (same CP DB the collector reads).
    sqlx::query(
        "INSERT INTO public.maintenance_pause (job, reason, paused_at) \
         VALUES ('deletion_runner', 'e7 builder live', now()) \
         ON CONFLICT (job) DO UPDATE SET paused_at = EXCLUDED.paused_at, reason = EXCLUDED.reason",
    )
    .execute(&world.admin)
    .await
    .expect("pause");
    let paused = job.run_at(closed_until).await.expect("run_at paused");
    assert!(paused.paused);
    sqlx::query("DELETE FROM public.maintenance_pause WHERE job = 'deletion_runner'")
        .execute(&world.admin)
        .await
        .expect("unpause");

    // Explicit rebuild library entry (M3) — owner 4-06/4-07.
    let explicit = job
        .rebuild_explicit(
            &[ProjectDay {
                project_id: project,
                environment_id: environment,
                analytic_date: day,
            }],
            closed_until,
        )
        .await
        .expect("explicit");
    assert!(explicit.days_built >= 1 || explicit.leader_contended || explicit.paused);
}
