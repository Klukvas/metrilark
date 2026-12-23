//! One property key, deleted after the fact (ADR-0006 §9): `mapFilter` on
//! raw and staging, the quarantine rows whose payload holds the name (their
//! count goes to `diag_purge`), a rebuild of the days still within raw, and
//! a DELETE of the key's `agg_dim_daily` / `diag_daily` rows on older days.
//! Mutations name the key by hash only (К-32); the name itself travels only
//! as a parameter of a read.
use super::client::{MaintClient, MaintError};
use super::mutation::{MaintTable, Mutation, RawTable, drop_property_key, issue};
use crate::builder::ProjectDay;
use chrono::NaiveDate;
use uuid::Uuid;

const KEY_ROWS_RAW: &str = include_str!("key_rows_raw.ch.sql");
const KEY_ROWS_COLUMN: &str = include_str!("key_rows_column.ch.sql");
const KEY_REBUILD_DAYS: &str = include_str!("key_rebuild_days.ch.sql");
const DELETE_KEY_ROWS: &str = include_str!("delete_key_rows.ch.sql");
const QUARANTINE_WITH_KEY: &str = include_str!("quarantine_with_key.ch.sql");
const DELETE_QUARANTINE_EVENTS: &str = include_str!("delete_quarantine_events.ch.sql");
const INSERT_DIAG_PURGE: &str = include_str!("insert_diag_purge.ch.sql");

/// The `diag_purge` kind of the quarantine count.
pub const QUARANTINE_PURGED: &str = "quarantine_purged";

/// A key of a project, with the hashes its mutations use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub project: Uuid,
    pub name: String,
    pub hash: u64,
    /// Hash of `prop:<name>`, the key's `agg_dim_daily` dimension.
    pub dimension_hash: u64,
}

impl Key {
    pub async fn resolve(
        client: &MaintClient,
        project: Uuid,
        name: &str,
    ) -> Result<Self, MaintError> {
        Ok(Self {
            project,
            name: name.to_owned(),
            hash: client.key_hash(name).await?,
            dimension_hash: client.key_hash(&format!("prop:{name}")).await?,
        })
    }
}

/// Quarantine rows of one partition and day whose payload holds the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantineRows {
    pub partition: NaiveDate,
    pub organization: Uuid,
    pub environment: Uuid,
    pub generation: u64,
    pub analytic_date: NaiveDate,
    pub event_ids: Vec<String>,
}

/// What is left of a key, in the order it is cleaned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyWork {
    /// Raw or staging partitions holding the key, and quarantine rows.
    Rows {
        raw: Vec<(RawTable, NaiveDate)>,
        quarantine: Vec<QuarantineRows>,
    },
    /// Raw is clean: these days are rebuilt from it.
    Rebuild(Vec<ProjectDay>),
    /// Days beyond raw keep the key's aggregate and diagnostic rows.
    Columns(Vec<(MaintTable, NaiveDate)>),
    Done,
}

#[derive(clickhouse::Row, serde::Deserialize)]
struct Day {
    #[serde(with = "clickhouse::serde::uuid")]
    environment_id: Uuid,
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
}

/// The first unfinished stage of the key's cleaning.
pub async fn work(client: &MaintClient, key: &Key) -> Result<KeyWork, MaintError> {
    let mut raw = Vec::new();
    for table in [RawTable::EventsRaw, RawTable::EventsRawStaging] {
        for day in raw_days(client, table, key).await? {
            raw.push((table, day.analytic_date));
        }
    }
    let quarantine = quarantine_rows(client, key).await?;
    if !raw.is_empty() || !quarantine.is_empty() {
        return Ok(KeyWork::Rows { raw, quarantine });
    }
    let rebuild = rebuild_days(client, key).await?;
    if !rebuild.is_empty() {
        return Ok(KeyWork::Rebuild(rebuild));
    }
    let mut columns = Vec::new();
    for (table, column) in [
        (MaintTable::AggDimDaily, "dimension"),
        (MaintTable::DiagDaily, "key"),
    ] {
        let hash = column_hash(key, table);
        for day in column_days(client, table, column, key.project, hash).await? {
            columns.push((table, day.analytic_date));
        }
    }
    columns.dedup();
    Ok(if columns.is_empty() {
        KeyWork::Done
    } else {
        KeyWork::Columns(columns)
    })
}

/// `mapFilter` of the key in one raw or staging partition.
pub async fn drop_in_raw(
    client: &MaintClient,
    table: RawTable,
    partition: NaiveDate,
    key: &Key,
) -> Result<Mutation, MaintError> {
    drop_property_key(client, table, partition, key.project, key.hash).await
}

/// DELETE of the key's rows in one `agg_dim_daily` or `diag_daily` partition.
pub async fn delete_column_rows(
    client: &MaintClient,
    table: MaintTable,
    partition: NaiveDate,
    key: &Key,
) -> Result<Mutation, MaintError> {
    let column = match table {
        MaintTable::AggDimDaily => "dimension",
        MaintTable::DiagDaily => "key",
        _ => return Err(MaintError::UnexpectedValue),
    };
    let hash = column_hash(key, table);
    issue(client, table, |ch| {
        ch.query(DELETE_KEY_ROWS)
            .param("table", table.as_str())
            .param("column", column)
            .param("partition", partition)
            .param("project", key.project)
            .param("key_hash", hash)
    })
    .await
}

/// DELETE of the quarantine rows by `event_id`, then their count in
/// `diag_purge` with the rows' `generation` (К-29). A mutation killed and
/// issued again counts its rows twice: a diagnostic counter, kept simple.
pub async fn purge_quarantine(
    client: &MaintClient,
    project: Uuid,
    rows: &QuarantineRows,
) -> Result<Mutation, MaintError> {
    let mutation = issue(client, MaintTable::Quarantine, |ch| {
        ch.query(DELETE_QUARANTINE_EVENTS)
            .param("partition", rows.partition)
            .param("project", project)
            .param("event_ids", rows.event_ids.clone())
    })
    .await?;
    client
        .ch()
        .query(INSERT_DIAG_PURGE)
        .param("organization", rows.organization)
        .param("project", project)
        .param("environment", rows.environment)
        .param("generation", rows.generation)
        .param("analytic_date", rows.analytic_date)
        .param("kind", QUARANTINE_PURGED)
        .param("value", rows.event_ids.len() as u64)
        .execute()
        .await?;
    Ok(mutation)
}

fn column_hash(key: &Key, table: MaintTable) -> u64 {
    if table == MaintTable::AggDimDaily {
        key.dimension_hash
    } else {
        key.hash
    }
}

async fn raw_days(
    client: &MaintClient,
    table: RawTable,
    key: &Key,
) -> Result<Vec<Day>, MaintError> {
    Ok(client
        .ch()
        .query(KEY_ROWS_RAW)
        .param("table", MaintTable::from(table).as_str())
        .param("project", key.project)
        .param("key_hash", key.hash)
        .fetch_all::<Day>()
        .await?)
}

async fn column_days(
    client: &MaintClient,
    table: MaintTable,
    column: &str,
    project: Uuid,
    hash: u64,
) -> Result<Vec<Day>, MaintError> {
    Ok(client
        .ch()
        .query(KEY_ROWS_COLUMN)
        .param("table", table.as_str())
        .param("column", column)
        .param("project", project)
        .param("key_hash", hash)
        .fetch_all::<Day>()
        .await?)
}

async fn rebuild_days(client: &MaintClient, key: &Key) -> Result<Vec<ProjectDay>, MaintError> {
    let days = client
        .ch()
        .query(KEY_REBUILD_DAYS)
        .param("project", key.project)
        .param("key_hash", key.hash)
        .param("dimension_hash", key.dimension_hash)
        .fetch_all::<Day>()
        .await?;
    Ok(days
        .into_iter()
        .map(|day| ProjectDay {
            project_id: key.project,
            environment_id: day.environment_id,
            analytic_date: day.analytic_date,
        })
        .collect())
}

async fn quarantine_rows(
    client: &MaintClient,
    key: &Key,
) -> Result<Vec<QuarantineRows>, MaintError> {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Row {
        #[serde(with = "clickhouse::serde::chrono::date")]
        partition: NaiveDate,
        #[serde(with = "clickhouse::serde::uuid")]
        organization_id: Uuid,
        #[serde(with = "clickhouse::serde::uuid")]
        environment_id: Uuid,
        generation: u64,
        #[serde(with = "clickhouse::serde::chrono::date")]
        analytic_date: NaiveDate,
        event_ids: Vec<String>,
    }
    // The name as a JSON string: any occurrence counts, key or value
    // (conservative, ADR-0006 §9).
    let needle = serde_json::to_string(&key.name).map_err(|_| MaintError::UnexpectedValue)?;
    let rows = client
        .ch()
        .query(QUARANTINE_WITH_KEY)
        .param("project", key.project)
        .param("needle", needle)
        .fetch_all::<Row>()
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| QuarantineRows {
            partition: row.partition,
            organization: row.organization_id,
            environment: row.environment_id,
            generation: row.generation,
            analytic_date: row.analytic_date,
            event_ids: row.event_ids,
        })
        .collect())
}
