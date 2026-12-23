//! 4-07 S20 live ClickHouse 26.8: a TTL drop of a staging partition shows in
//! `system.part_log` in the shape the floor reads (`TTL_DROP_EVENT`,
//! `TTL_DROP_REASONS`), `query_ro` reads the floor after it, and `maint`
//! keeps it in `staging_raw_floor`. Registered via
//! `scripts/ci.sh --only integration`.
//!
//! The dropped day lies 8–307 days behind ClickHouse's own date: raw of it
//! is past the 7-day TTL anyway, so the floor it leaves on the shared CI
//! server only states what is true there. A fresh day each run keeps the
//! partition new, so its TTL merge is not held back by an earlier one.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use chrono::{Days, NaiveDate};
use clickhouse::{Client, Row};
use metrilark_core::config::Settings;
use metrilark_processing::deletion::ch::MaintClient;
use metrilark_processing::staging_floor::keep_staging_floor;
use metrilark_storage::staging_floor::{
    STAGING_RAW_TABLE, TTL_DROP_EVENT, TTL_DROP_REASONS, load_staging_floor, newest_ttl_drop,
};
use serde::Deserialize;
use std::time::{Duration, Instant};
use uuid::Uuid;

const TODAY: &str = "SELECT today() AS day";
const INSERT_STAGING: &str = "INSERT INTO {table:Identifier} (project_id, environment_id, analytic_date, event_id) SELECT {project:UUID}, {environment:UUID}, {day:Date}, toString(generateUUIDv4())";
const COUNT_DAY: &str =
    "SELECT count() AS n FROM {table:Identifier} WHERE analytic_date = {day:Date}";
const FLUSH_LOGS: &str = "SYSTEM FLUSH LOGS";
const PART_EVENTS: &str = "SELECT toString(event_type) AS event_type, toString(merge_reason) AS merge_reason FROM system.part_log WHERE database = currentDatabase() AND table = {table:String} AND partition_id = {partition:String} ORDER BY event_time";
const KEPT_FLOOR: &str =
    "SELECT max(floor_date) AS day FROM staging_raw_floor WHERE isNull(unknown_since)";
/// Background TTL merges pick a newly expired partition within seconds;
/// past this the shape (or the scheduling) differs and the test says how.
const DROP_WAIT: Duration = Duration::from_secs(120);

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

fn login(user: &str, password: &str) -> Client {
    Client::default()
        .with_url(env("METRILARK__CLICKHOUSE__URL"))
        .with_user(user)
        .with_password(password)
        .with_database("metrilark")
}

fn password(names: &[&str]) -> String {
    names
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .unwrap_or_else(|| panic!("none of {names:?} is set"))
}

#[derive(Row, Deserialize)]
struct DayRow {
    #[serde(with = "clickhouse::serde::chrono::date")]
    day: NaiveDate,
}

#[derive(Row, Deserialize)]
struct CountRow {
    n: u64,
}

#[derive(Row, Deserialize, Debug)]
struct PartEvent {
    event_type: String,
    merge_reason: String,
}

/// Waits for the TTL drop of `partition`; panics with the events seen.
async fn wait_for_drop(admin: &Client, partition: &str) {
    let deadline = Instant::now() + DROP_WAIT;
    loop {
        admin.query(FLUSH_LOGS).execute().await.expect("flush logs");
        let events = admin
            .query(PART_EVENTS)
            .param("table", STAGING_RAW_TABLE)
            .param("partition", partition)
            .fetch_all::<PartEvent>()
            .await
            .expect("part_log");
        let dropped = events.iter().any(|event| {
            event.event_type == TTL_DROP_EVENT
                && TTL_DROP_REASONS.contains(&event.merge_reason.as_str())
        });
        if dropped {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "no TTL drop of partition {partition} in the expected shape \
             ({TTL_DROP_EVENT}, {TTL_DROP_REASONS:?}); part_log has {events:?}"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn staging_floor_from_part_log_ttl_drop() {
    let settings = Settings::load().expect("settings");
    metrilark_storage::clickhouse_migrations::migrate_clickhouse(&settings.clickhouse)
        .await
        .expect("migrate-clickhouse");
    let admin = metrilark_storage::clickhouse::client(&settings.clickhouse).expect("admin");
    let worker = login("worker", &env("METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD"));
    let query_ro = login(
        "query_ro",
        &password(&[
            "METRILARK_DEV_CLICKHOUSE_QUERY_RO_PASSWORD",
            "METRILARK__CLICKHOUSE_QUERY__PASSWORD",
        ]),
    );
    let maint = MaintClient::new(
        metrilark_storage::clickhouse::client_with_timeouts_named(
            &settings.clickhouse_maint,
            "clickhouse_maint",
            None,
        )
        .expect("clickhouse_maint"),
    );

    let today = admin
        .query(TODAY)
        .fetch_one::<DayRow>()
        .await
        .expect("today")
        .day;
    let offset = u64::try_from(Uuid::new_v4().as_u128() % 300).expect("offset");
    let day = today - Days::new(8 + offset);
    let partition = day.format("%Y%m%d").to_string();
    worker
        .query(INSERT_STAGING)
        .param("table", STAGING_RAW_TABLE)
        .param("project", Uuid::new_v4())
        .param("environment", Uuid::new_v4())
        .param("day", day)
        .execute()
        .await
        .expect("expired staging row");

    wait_for_drop(&admin, &partition).await;
    let left = admin
        .query(COUNT_DAY)
        .param("table", STAGING_RAW_TABLE)
        .param("day", day)
        .fetch_one::<CountRow>()
        .await
        .expect("count")
        .n;
    assert_eq!(left, 0, "the dropped day still has rows");

    // query_ro reads the drop through its column grant: the floor is past
    // the dropped day (a later drop of another run may lift it further).
    let seen = newest_ttl_drop(&query_ro)
        .await
        .expect("query_ro part_log read")
        .expect("a drop");
    assert!(seen.floor > day, "floor {} not after {day}", seen.floor);
    let read = load_staging_floor(&query_ro)
        .await
        .expect("query_ro floor read");
    assert_eq!(read.dropped, Some(seen));

    // maint keeps it: the floor no longer depends on part_log's 30 days.
    let kept = keep_staging_floor(&maint)
        .await
        .expect("maint keeps the floor")
        .expect("a drop to keep");
    assert!(kept.floor > day);
    let stored = admin
        .query(KEPT_FLOOR)
        .fetch_one::<DayRow>()
        .await
        .expect("kept floor")
        .day;
    assert!(stored >= kept.floor, "kept {stored} below {}", kept.floor);
    let reread = load_staging_floor(&query_ro).await.expect("reread");
    assert!(reread.kept.is_some_and(|floor| floor.floor >= kept.floor));
}
