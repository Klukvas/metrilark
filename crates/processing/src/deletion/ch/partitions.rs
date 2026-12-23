//! Where pending projects have rows (ADR-0006 §9: a partition is rewritten
//! only where they have rows), what is left of them, and the mutations still
//! running on the deletion tables. Reads only, as `maint`.
use super::client::{MaintClient, MaintError};
use super::mutation::MaintTable;
use chrono::{DateTime, NaiveDate, Utc};
use uuid::Uuid;

const ROWS_BY_DATE: &str = include_str!("rows_by_date.ch.sql");
const ROWS_DIRTY_DAYS: &str = include_str!("rows_dirty_days.ch.sql");
const ROWS_QUARANTINE: &str = include_str!("rows_quarantine.ch.sql");
const ROWS_BELOW_FLOOR: &str = include_str!("rows_below_floor.ch.sql");
const REMAINING_ROWS: &str = include_str!("remaining_rows.ch.sql");
const UNFINISHED_MUTATIONS: &str = include_str!("unfinished_mutations.ch.sql");
const ORGANIZATION_PROJECTS: &str = include_str!("organization_projects.ch.sql");

/// The projects with rows in one partition of one table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionRows {
    pub table: MaintTable,
    pub partition: NaiveDate,
    pub projects: Vec<Uuid>,
}

#[derive(clickhouse::Row, serde::Deserialize)]
struct Row {
    #[serde(with = "clickhouse::serde::chrono::date")]
    partition: NaiveDate,
    projects: Vec<String>,
}

/// Partitions of `table` where any of `projects` has rows.
pub async fn with_rows(
    client: &MaintClient,
    table: MaintTable,
    projects: &[Uuid],
) -> Result<Vec<PartitionRows>, MaintError> {
    if projects.is_empty() {
        return Ok(Vec::new());
    }
    // dirty_days and quarantine are partitioned by insert and accept time.
    let query = match table {
        MaintTable::DirtyDays => client.ch().query(ROWS_DIRTY_DAYS),
        MaintTable::Quarantine => client.ch().query(ROWS_QUARANTINE),
        _ => client
            .ch()
            .query(ROWS_BY_DATE)
            .param("table", table.as_str()),
    };
    let rows = query
        .param("projects", projects.to_vec())
        .fetch_all::<Row>()
        .await?;
    collect(table, rows)
}

/// Partitions of an `analytic_date` table below each project's floor (and
/// below `below`, so ClickHouse prunes the newer partitions).
pub async fn below_floors(
    client: &MaintClient,
    table: MaintTable,
    floors: &[(Uuid, NaiveDate)],
) -> Result<Vec<PartitionRows>, MaintError> {
    let Some(below) = floors.iter().map(|(_, floor)| *floor).max() else {
        return Ok(Vec::new());
    };
    let (projects, dates): (Vec<Uuid>, Vec<NaiveDate>) = floors.iter().copied().unzip();
    let rows = client
        .ch()
        .query(ROWS_BELOW_FLOOR)
        .param("table", table.as_str())
        .param("projects", projects)
        .param("below", below)
        .param("floors", dates)
        .fetch_all::<Row>()
        .await?;
    collect(table, rows)
}

/// Rows of the projects left in all deletion tables.
pub async fn remaining(client: &MaintClient, projects: &[Uuid]) -> Result<u64, MaintError> {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Count {
        rows: u64,
    }
    if projects.is_empty() {
        return Ok(0);
    }
    let count = client
        .ch()
        .query(REMAINING_ROWS)
        .param("projects", projects.to_vec())
        .fetch_one::<Count>()
        .await?;
    Ok(count.rows)
}

/// Every project with rows of the organization, its earlier deleted and
/// orphaned projects included (ADR-0007 п. 8): `dirty_days` carries no
/// organization, the other tables do.
pub async fn organization_projects(
    client: &MaintClient,
    organization: Uuid,
) -> Result<Vec<Uuid>, MaintError> {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Project {
        project: String,
    }
    let rows = client
        .ch()
        .query(ORGANIZATION_PROJECTS)
        .param("organization", organization)
        .fetch_all::<Project>()
        .await?;
    rows.iter()
        .map(|row| Uuid::parse_str(&row.project).map_err(|_| MaintError::UnexpectedValue))
        .collect()
}

/// A mutation on a deletion table that is not done yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unfinished {
    pub table: String,
    pub mutation_id: String,
    pub failed: bool,
    pub created: DateTime<Utc>,
}

pub async fn unfinished(client: &MaintClient) -> Result<Vec<Unfinished>, MaintError> {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Mutation {
        table: String,
        mutation_id: String,
        failed: bool,
        created: u32,
    }
    let tables: Vec<&str> = MaintTable::ALL.iter().map(|table| table.as_str()).collect();
    let rows = client
        .ch()
        .query(UNFINISHED_MUTATIONS)
        .param("tables", tables)
        .fetch_all::<Mutation>()
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok(Unfinished {
                created: DateTime::from_timestamp(i64::from(row.created), 0)
                    .ok_or(MaintError::ClockInvalid)?,
                table: row.table,
                mutation_id: row.mutation_id,
                failed: row.failed,
            })
        })
        .collect()
}

fn collect(table: MaintTable, rows: Vec<Row>) -> Result<Vec<PartitionRows>, MaintError> {
    rows.into_iter()
        .map(|row| {
            let projects = row
                .projects
                .iter()
                .map(|id| Uuid::parse_str(id).map_err(|_| MaintError::UnexpectedValue))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(PartitionRows {
                table,
                partition: row.partition,
                projects,
            })
        })
        .collect()
}
