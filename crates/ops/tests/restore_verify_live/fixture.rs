//! The throwaway stores of the file's header and the rows the checks read.
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use clickhouse::Client;
use metrilark_ops::restore::cp_restore::ProjectFloors;
use metrilark_processing::builder::{
    DayTotals, ProjectDay, agg_totals, dim_hash_from_rows, dim_rows,
};
use metrilark_processing::mapping::{
    BillClass, CURRENT_MAPPING_V, EnvKind, JournalEvent, SourceClass, map_journal_event,
};
use metrilark_processing::registry::RegistrySnapshot;
use metrilark_processing::write::{AnalyticsWriter, WriteBatch};
use metrilark_processing::{BuildDayRequest, SourceCursor, replace_day};
use serde_json::json;
use std::collections::BTreeSet;
use uuid::Uuid;

pub fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} points at the throwaway stores"))
}

/// Every ClickHouse login of the throwaway server has the one fixture password.
pub fn login(user: &str) -> Client {
    Client::default()
        .with_url(env("METRILARK_S23B_CH_URL"))
        .with_user(user)
        .with_password(env("METRILARK_S23B_CH_PASSWORD"))
        .with_database("metrilark")
}

pub fn admin() -> Client {
    login("metrilark").with_setting("mutations_sync", "2")
}

pub fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2031, 3, 4).expect("day")
}

const TRUNCATE_RAW: &str = "TRUNCATE TABLE metrilark.events_raw";
const TRUNCATE_AGG_DAY: &str = "TRUNCATE TABLE metrilark.agg_day";
const TRUNCATE_AGG_DIM: &str = "TRUNCATE TABLE metrilark.agg_dim_daily";
const TRUNCATE_CHECKPOINT: &str = "TRUNCATE TABLE metrilark.ingest_checkpoint";

/// Raw, aggregates and checkpoints of earlier tests would be sampled too.
pub async fn clean_slate() {
    let admin = admin();
    admin
        .query(TRUNCATE_RAW)
        .execute()
        .await
        .expect("truncate raw");
    admin
        .query(TRUNCATE_AGG_DAY)
        .execute()
        .await
        .expect("truncate agg_day");
    admin
        .query(TRUNCATE_AGG_DIM)
        .execute()
        .await
        .expect("truncate agg_dim_daily");
    admin
        .query(TRUNCATE_CHECKPOINT)
        .execute()
        .await
        .expect("truncate ingest_checkpoint");
}

pub struct Seeded {
    pub organization: Uuid,
    pub project: Uuid,
    pub environment: Uuid,
}

impl Seeded {
    pub fn project_day(&self) -> ProjectDay {
        ProjectDay {
            project_id: self.project,
            environment_id: self.environment,
            analytic_date: day(),
        }
    }
}

fn payload(day_start: &str, occurred_ms: i64) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "name": "pageview", "occurred_at": occurred_ms, "project_tz": "UTC",
        "day_start": day_start, "config_version": 4, "visitor_id": 42,
        "url": { "host": "example.com", "path": "/" },
        "redacted_rules": {}, "redacted_keys": {}, "removed_keys": [],
        "device_type": "desktop", "properties": {"plan": "pro"}
    }))
    .expect("payload")
}

/// Three pageviews of a fresh project on [`day`], written as the worker does.
pub async fn seed_raw() -> Seeded {
    let seeded = Seeded {
        organization: Uuid::new_v4(),
        project: Uuid::new_v4(),
        environment: Uuid::new_v4(),
    };
    let day_start = format!("{}T00:00:00Z", day());
    let bodies: Vec<Vec<u8>> = (0..3)
        .map(|i| payload(&day_start, 1_893_888_000_000 + i))
        .collect();
    let mut batch = WriteBatch::default();
    let deleted = BTreeSet::new();
    for (i, body) in bodies.iter().enumerate() {
        let event_id = format!("s23b-{}-{i}", seeded.project);
        let event = JournalEvent {
            organization_id: seeded.organization,
            project_id: seeded.project,
            environment_id: seeded.environment,
            generation: 1,
            source_class: SourceClass::PublicBrowser,
            event_id: &event_id,
            accepted_at: Utc
                .with_ymd_and_hms(2031, 3, 4, 12, 0, 0)
                .single()
                .expect("time")
                + chrono::Duration::seconds(i as i64),
            analytic_date: day(),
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
            payload: body,
        };
        let mapped = map_journal_event(&event, CURRENT_MAPPING_V, &deleted).expect("map");
        batch.push_raw(mapped.target, mapped.row);
    }
    AnalyticsWriter::new(login("worker"))
        .write_batch(&batch)
        .await
        .expect("raw rows");
    seeded
}

/// The day's aggregates, as the builder stores them.
pub async fn build_day(seeded: &Seeded) {
    let request = BuildDayRequest {
        day: day(),
        rebuild: vec![(seeded.project, seeded.environment)],
        source: SourceCursor {
            epoch: 1,
            txid: 6000,
            seq: 6000,
        },
        registry: RegistrySnapshot::default(),
        invalidate_marker_first: false,
    };
    replace_day(&login("builder"), &request)
        .await
        .expect("replace_day");
}

/// What the freeze writer would have stored for the built day.
pub async fn frozen_digest(seeded: &Seeded) -> (DayTotals, [u8; 32]) {
    let builder = login("builder");
    let totals = agg_totals(&builder, seeded.project_day())
        .await
        .expect("totals")
        .expect("agg_day row");
    let rows = dim_rows(&builder, seeded.project_day())
        .await
        .expect("dim rows");
    (totals, dim_hash_from_rows(rows))
}

pub fn no_floors() -> Vec<ProjectFloors> {
    Vec::new()
}

pub async fn ingest_checkpoint(stream: &str, epoch: u32, written_at: DateTime<Utc>) {
    admin()
        .query(
            "INSERT INTO metrilark.ingest_checkpoint (dataset_id, activation_id, stream, journal_epoch, position_kind, journal_txid, journal_seq, accepted_at, processed_until, written_at) \
             SELECT generateUUIDv4(), generateUUIDv4(), {stream:String}, {epoch:UInt32}, {kind:String}, 100, 100, toDateTime64({at:String}, 6, {zone:String}), toDateTime64({at:String}, 6, {zone:String}), toDateTime64({at:String}, 6, {zone:String})",
        )
        .param("stream", stream)
        .param("epoch", epoch)
        .param("kind", "known")
        .param("zone", "UTC")
        .param("at", written_at.format("%Y-%m-%d %H:%M:%S").to_string())
        .execute()
        .await
        .expect("checkpoint row");
}
