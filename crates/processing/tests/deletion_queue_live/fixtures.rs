//! Clock points, the leader-lock stand-in, and the rows and waits the queue
//! tests need beyond the `maint_live` support.

use crate::support::{maint_login, worker};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use clickhouse::Client;
use metrilark_processing::deletion::ack::JournalSide;
use metrilark_processing::deletion::ch::MaintClient;
use metrilark_processing::deletion::ch::queue::MutationQueue;
use metrilark_processing::journal::LeaderError;
use std::time::Duration;
use uuid::Uuid;

const STOP_MERGES: &str = "SYSTEM STOP MERGES visits";
const START_MERGES: &str = "SYSTEM START MERGES visits";
const INSERT_QUARANTINE: &str = "INSERT INTO quarantine (organization_id, project_id, environment_id, generation, event_id, accepted_at, analytic_date, payload) SELECT {organization:UUID}, {project:UUID}, {environment:UUID}, {generation:UInt64}, generateUUIDv4(), toDateTime64({day:Date}, 6, 'UTC'), {day:Date}, {payload:String}";
const KEY_ROWS: &str = "SELECT count() AS n FROM events_raw WHERE project_id = {project:UUID} AND mapContains(properties, {key:String})";

/// The processing leader lock as the runner sees it: held or not.
pub struct Lead(pub bool);

impl JournalSide for Lead {
    async fn lead(&mut self) -> Result<bool, LeaderError> {
        Ok(self.0)
    }
    async fn cursor_registry_seq(&mut self) -> Result<i64, LeaderError> {
        Ok(0)
    }
}

/// A moment of the test day; the windows are 01:00–03:00 and 10:00–12:00.
pub fn at(hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 16, hour, minute, 0)
        .single()
        .expect("time")
}

/// An ack an hour old on ClickHouse's clock: no worker INSERT that old runs.
pub async fn old_ack(maint: &MaintClient) -> DateTime<Utc> {
    maint.now().await.expect("clock") - chrono::Duration::hours(1)
}

pub fn queue(maint: MaintClient) -> MutationQueue {
    MutationQueue::new(maint, Duration::ZERO)
}

/// Waits until no mutation of the deletion tables is unfinished (60 s).
pub async fn drained(queue: &MutationQueue) {
    for _ in 0..120 {
        if queue.purged(&[]).await.expect("unfinished") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("mutations did not finish");
}

/// The migration admin: only it may stop merges.
fn admin() -> Client {
    Client::default()
        .with_url(std::env::var("METRILARK__CLICKHOUSE__URL").expect("url"))
        .with_user(
            std::env::var("METRILARK__CLICKHOUSE__USER").unwrap_or_else(|_| "metrilark".into()),
        )
        .with_password(std::env::var("METRILARK__CLICKHOUSE__PASSWORD").expect("admin password"))
        .with_database("metrilark")
}

/// Holds every `visits` mutation unfinished, like one still running at 03:00.
pub async fn merges(running: bool) {
    let admin = admin();
    let query = if running {
        admin.query(START_MERGES)
    } else {
        admin.query(STOP_MERGES)
    };
    query.execute().await.expect("merges");
}

pub async fn quarantine_row(
    organization: Uuid,
    project: Uuid,
    environment: Uuid,
    generation: u64,
    day: NaiveDate,
    payload: &str,
) {
    worker()
        .query(INSERT_QUARANTINE)
        .param("organization", organization)
        .param("project", project)
        .param("environment", environment)
        .param("generation", generation)
        .param("day", day)
        .param("payload", payload)
        .execute()
        .await
        .expect("quarantine row");
}

/// Raw rows of the project that still hold the key.
pub async fn key_rows(project: Uuid, key: &str) -> u64 {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Row {
        n: u64,
    }
    maint_login()
        .query(KEY_ROWS)
        .param("project", project)
        .param("key", key)
        .fetch_one::<Row>()
        .await
        .expect("key rows")
        .n
}
