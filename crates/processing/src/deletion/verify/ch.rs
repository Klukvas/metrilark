//! The ClickHouse half of `deleting.verifying` (ADR-0007 п. 12), as `maint`:
//! rows per table, the job's mutations, and the parts a mutation left behind.
use crate::deletion::ch::MaintClient;
use crate::deletion::ch::MaintError;
use crate::deletion::ch::keys::Key;
use crate::deletion::ch::mutation::MaintTable;
use chrono::{DateTime, Days, NaiveDate, Utc};
use std::collections::BTreeMap;
use uuid::Uuid;

const PROJECT_ROWS: &str = include_str!("project_rows.ch.sql");
const KEY_ROWS: &str = include_str!("key_rows.ch.sql");
const JOB_MUTATIONS: &str = include_str!("job_mutations.ch.sql");
const INACTIVE_PARTS: &str = include_str!("inactive_parts.ch.sql");
const DETACHED_PARTS: &str = include_str!("detached_parts.ch.sql");

/// How ClickHouse 26.8 writes the partition of `DELETE|UPDATE … IN PARTITION
/// {partition:Date}` into `system.mutations.command`: a day number.
const PARTITION_MARK: &str = "IN PARTITION _CAST(";

/// Rows left per table.
pub type TableRows = BTreeMap<&'static str, u64>;

#[derive(clickhouse::Row, serde::Deserialize)]
struct ProjectRows {
    events_raw: u64,
    events_raw_staging: u64,
    visits: u64,
    agg_day: u64,
    agg_15m: u64,
    agg_dim_daily: u64,
    diag_daily: u64,
    diag_purge: u64,
    dirty_days: u64,
    quarantine: u64,
}

/// `count()` by `project_id` in every deletion table, `diag_purge` included.
pub async fn project_rows(
    client: &MaintClient,
    projects: &[Uuid],
) -> Result<TableRows, MaintError> {
    if projects.is_empty() {
        return Ok(MaintTable::ALL
            .iter()
            .map(|table| (table.as_str(), 0))
            .collect());
    }
    let row = client
        .ch()
        .query(PROJECT_ROWS)
        .param("projects", projects.to_vec())
        .fetch_one::<ProjectRows>()
        .await?;
    Ok(BTreeMap::from([
        ("events_raw", row.events_raw),
        ("events_raw_staging", row.events_raw_staging),
        ("visits", row.visits),
        ("agg_day", row.agg_day),
        ("agg_15m", row.agg_15m),
        ("agg_dim_daily", row.agg_dim_daily),
        ("diag_daily", row.diag_daily),
        ("diag_purge", row.diag_purge),
        ("dirty_days", row.dirty_days),
        ("quarantine", row.quarantine),
    ]))
}

#[derive(clickhouse::Row, serde::Deserialize)]
struct KeyRows {
    events_raw: u64,
    events_raw_staging: u64,
    agg_dim_daily: u64,
    diag_daily: u64,
    quarantine: u64,
}

/// Traces of a property key: the name in `properties`, `redacted_keys` or
/// `removed_keys` of raw and staging, its `prop:<key>` dimension, its
/// `diag_daily` rows and quarantine payloads naming it.
pub async fn key_rows(client: &MaintClient, key: &Key) -> Result<TableRows, MaintError> {
    let needle = serde_json::to_string(&key.name).map_err(|_| MaintError::UnexpectedValue)?;
    let row = client
        .ch()
        .query(KEY_ROWS)
        .param("project", key.project)
        .param("key_hash", key.hash)
        .param("dimension_hash", key.dimension_hash)
        .param("needle", needle)
        .fetch_one::<KeyRows>()
        .await?;
    Ok(BTreeMap::from([
        ("events_raw", row.events_raw),
        ("events_raw_staging", row.events_raw_staging),
        ("agg_dim_daily", row.agg_dim_daily),
        ("diag_daily", row.diag_daily),
        ("quarantine", row.quarantine),
    ]))
}

/// A mutation of the job: one naming its project in a deletion table since
/// the ack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobMutation {
    pub table: String,
    pub mutation_id: String,
    pub done: bool,
    pub failed: bool,
    /// Parts with a lower `data_version` predate the mutation.
    pub version: Option<u64>,
    pub partition: Option<NaiveDate>,
}

pub async fn job_mutations(
    client: &MaintClient,
    since: DateTime<Utc>,
    projects: &[Uuid],
) -> Result<Vec<JobMutation>, MaintError> {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Row {
        table: String,
        mutation_id: String,
        command: String,
        is_done: u8,
        failed: bool,
    }
    if projects.is_empty() {
        return Ok(Vec::new());
    }
    let needles: Vec<String> = projects.iter().map(Uuid::to_string).collect();
    let rows = client
        .ch()
        .query(JOB_MUTATIONS)
        .param("tables", deletion_tables())
        .param("since", since.timestamp())
        .param("needles", needles)
        .fetch_all::<Row>()
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| JobMutation {
            version: mutation_version(&row.mutation_id),
            partition: command_partition(&row.command),
            table: row.table,
            mutation_id: row.mutation_id,
            done: row.is_done == 1,
            failed: row.failed,
        })
        .collect())
}

/// Parts of the mutated partitions that still hold data from before a job
/// mutation: inactive ones (they wait for removal) and detached ones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StaleParts {
    pub inactive: u64,
    pub detached: u64,
}

pub async fn stale_parts(
    client: &MaintClient,
    mutations: &[JobMutation],
) -> Result<StaleParts, MaintError> {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Inactive {
        table: String,
        partition: String,
        data_version: u64,
    }
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Detached {
        table: String,
        partition_id: Option<String>,
    }
    if mutations.is_empty() {
        return Ok(StaleParts::default());
    }
    let inactive = client
        .ch()
        .query(INACTIVE_PARTS)
        .param("tables", deletion_tables())
        .fetch_all::<Inactive>()
        .await?;
    let detached = client
        .ch()
        .query(DETACHED_PARTS)
        .param("tables", deletion_tables())
        .fetch_all::<Detached>()
        .await?;
    let older = |part: &Inactive| {
        mutations.iter().any(|mutation| {
            mutation.table == part.table
                && mutation
                    .partition
                    .is_none_or(|day| day.to_string() == part.partition)
                && mutation
                    .version
                    .is_none_or(|version| part.data_version < version)
        })
    };
    let in_mutated = |part: &Detached| {
        mutations.iter().any(|mutation| {
            mutation.table == part.table
                && match (mutation.partition, part.partition_id.as_deref()) {
                    (Some(day), Some(id)) => day.format("%Y%m%d").to_string() == id,
                    (None, _) => true,
                    (Some(_), None) => false,
                }
        })
    };
    Ok(StaleParts {
        inactive: inactive.iter().filter(|part| older(part)).count() as u64,
        detached: detached.iter().filter(|part| in_mutated(part)).count() as u64,
    })
}

fn deletion_tables() -> Vec<&'static str> {
    MaintTable::ALL.iter().map(|table| table.as_str()).collect()
}

/// `mutation_12.txt` → 12: the block number the mutation applies below.
fn mutation_version(mutation_id: &str) -> Option<u64> {
    mutation_id
        .strip_prefix("mutation_")?
        .strip_suffix(".txt")?
        .parse()
        .ok()
}

fn command_partition(command: &str) -> Option<NaiveDate> {
    let (_, rest) = command.split_once(PARTITION_MARK)?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let days: u64 = digits.parse().ok()?;
    NaiveDate::from_ymd_opt(1970, 1, 1)?.checked_add_days(Days::new(days))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutation_partition_and_version_come_from_system_mutations() {
        let command = "(DELETE IN PARTITION _CAST(20788, 'Date') WHERE project_id IN _CAST(['22222222-2222-2222-2222-222222222222'], 'Array(UUID)'))";
        assert_eq!(
            command_partition(command),
            NaiveDate::from_ymd_opt(2026, 12, 1)
        );
        assert_eq!(command_partition("(DELETE WHERE 1)"), None);
        assert_eq!(mutation_version("mutation_4.txt"), Some(4));
        assert_eq!(mutation_version("0000000004"), None);
    }
}
