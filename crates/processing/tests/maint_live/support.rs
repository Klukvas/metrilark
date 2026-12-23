//! Logins of the CI ClickHouse (`scripts/ci.sh --only integration`), rows
//! written the way their owners write them, and a worker INSERT that stalls
//! like a zombie: headers sent, body never finished.

use chrono::NaiveDate;
use clickhouse::Client;
use metrilark_core::config::Settings;
use metrilark_processing::deletion::ch::MaintClient;
use metrilark_processing::deletion::ch::mutation::{Mutation, MutationStatus, status};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use uuid::Uuid;

const INSERT_RAW: &str = "INSERT INTO {table:Identifier} (project_id, analytic_date, event_id, properties, redacted_keys, removed_keys) SELECT {project:UUID}, {day:Date}, generateUUIDv4(), map({key:String}, {value:String}, {kept:String}, {value:String}), map({key:String}, 1), [{key:String}, {kept:String}]";
const INSERT_VISIT: &str = "INSERT INTO visits (project_id, analytic_date, visitor_id) SELECT {project:UUID}, {day:Date}, 1";
const COUNT: &str = "SELECT count() AS n FROM {table:Identifier} WHERE project_id = {project:UUID} AND analytic_date = {day:Date}";
const PROCESSES: &str = "SELECT count() AS n FROM system.processes WHERE query_id = {id:String}";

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

/// Migrates as the admin, then the `maint` client from `clickhouse_maint`.
pub async fn maint() -> MaintClient {
    let settings = Settings::load().expect("settings");
    metrilark_storage::clickhouse_migrations::migrate_clickhouse(&settings.clickhouse)
        .await
        .expect("migrate-clickhouse");
    let client = metrilark_storage::clickhouse::client_with_timeouts_named(
        &settings.clickhouse_maint,
        "clickhouse_maint",
        None,
    )
    .expect("clickhouse_maint");
    MaintClient::new(client)
}

/// `maint` as a plain client, for the checks the primitives do not offer.
pub fn maint_login() -> Client {
    login("maint", &env("METRILARK__CLICKHOUSE_MAINT__PASSWORD"))
}

pub fn worker() -> Client {
    login("worker", &env("METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD"))
}

pub fn builder() -> Client {
    login("builder", &env("METRILARK__CLICKHOUSE_BUILDER__PASSWORD"))
}

/// A day of 2090 no other run picks, far from every TTL.
pub fn fresh_day() -> NaiveDate {
    let offset = u64::try_from(Uuid::new_v4().as_u128() % 360).expect("offset");
    NaiveDate::from_ymd_opt(2090, 1, 1).expect("day") + chrono::Days::new(offset)
}

pub async fn raw_row(table: &str, project: Uuid, day: NaiveDate, key: &str) {
    worker()
        .query(INSERT_RAW)
        .param("table", table)
        .param("project", project)
        .param("day", day)
        .param("key", key)
        .param("kept", "plan")
        .param("value", "v")
        .execute()
        .await
        .expect("raw row");
}

pub async fn visit(project: Uuid, day: NaiveDate) {
    builder()
        .query(INSERT_VISIT)
        .param("project", project)
        .param("day", day)
        .execute()
        .await
        .expect("visit");
}

pub async fn count(client: &Client, table: &str, project: Uuid, day: NaiveDate) -> u64 {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Row {
        n: u64,
    }
    client
        .query(COUNT)
        .param("table", table)
        .param("project", project)
        .param("day", day)
        .fetch_one::<Row>()
        .await
        .expect("count")
        .n
}

/// Waits until the mutation is done or failed (60 s).
pub async fn settled(client: &MaintClient, mutation: &Mutation) -> MutationStatus {
    for _ in 0..120 {
        let now = status(client, mutation).await.expect("status");
        if !matches!(now, MutationStatus::Running { .. }) {
            return now;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("mutation {mutation:?} did not settle");
}

pub async fn running(client: &Client, query_id: &str) -> bool {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Row {
        n: u64,
    }
    client
        .query(PROCESSES)
        .param("id", query_id)
        .fetch_one::<Row>()
        .await
        .expect("processes")
        .n
        > 0
}

/// A worker INSERT whose body never ends: ClickHouse runs it and waits, as it
/// does for a client that timed out after sending (ADR-0007 п. 5). The HTTP
/// handler parses the query from its first `max_query_size` (256 KiB) bytes,
/// so the stream sends more than that before it stalls; the rows never commit.
pub async fn stalled_insert(query_id: &str) -> TcpStream {
    const STALLED_ROWS: usize = 8_000;
    let url = env("METRILARK__CLICKHOUSE__URL");
    let address = url.trim_start_matches("http://").trim_end_matches('/');
    let mut stream = TcpStream::connect(address).await.expect("connect");
    let headers = format!(
        "POST /?database=metrilark&query_id={query_id}&query=INSERT%20INTO%20events_raw_staging%20(project_id)%20FORMAT%20TabSeparated HTTP/1.1\r\n\
         Host: {address}\r\nX-ClickHouse-User: worker\r\nX-ClickHouse-Key: {}\r\n\
         Transfer-Encoding: chunked\r\n\r\n",
        env("METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD")
    );
    let rows = format!("{}\n", Uuid::new_v4()).repeat(STALLED_ROWS);
    let chunk = format!("{:x}\r\n{rows}\r\n", rows.len());
    stream.write_all(headers.as_bytes()).await.expect("headers");
    stream.write_all(chunk.as_bytes()).await.expect("rows");
    stream
}

/// Waits until ClickHouse lists the query (10 s).
pub async fn listed(client: &Client, query_id: &str) {
    for _ in 0..100 {
        if running(client, query_id).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{query_id} never appeared in system.processes");
}
