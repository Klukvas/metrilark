//! Trial retention in ClickHouse (ADR-0007 п. 8, 4-06 D-7): the partitions
//! below each project's `raw_floor_date` / `agg_floor_date`, which 3-01
//! raises to D − 91 for trials, go by `DELETE IN PARTITION` in the same
//! window and under the same lock as deletions. The floors are the one
//! source of truth: the runner never reads subscription state.
use super::client::{MaintClient, MaintError};
use super::mutation::MaintTable;
use super::partitions::{PartitionRows, below_floors};
use chrono::NaiveDate;
use uuid::Uuid;

/// Raw tables are cut by `raw_floor_date`.
pub const RAW_RETENTION: [MaintTable; 2] = [MaintTable::EventsRaw, MaintTable::EventsRawStaging];
/// `visits` and the aggregates are cut by `agg_floor_date`.
pub const AGG_RETENTION: [MaintTable; 4] = [
    MaintTable::Visits,
    MaintTable::AggDay,
    MaintTable::Agg15m,
    MaintTable::AggDimDaily,
];

/// A project's 3-01 floors: data before them is hidden and goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Floors {
    pub project: Uuid,
    pub raw: Option<NaiveDate>,
    pub agg: Option<NaiveDate>,
}

/// Partitions with rows below the floors, raw tables first.
pub async fn below(
    client: &MaintClient,
    floors: &[Floors],
) -> Result<Vec<PartitionRows>, MaintError> {
    let raw: Vec<(Uuid, NaiveDate)> = floors
        .iter()
        .filter_map(|floor| floor.raw.map(|date| (floor.project, date)))
        .collect();
    let agg: Vec<(Uuid, NaiveDate)> = floors
        .iter()
        .filter_map(|floor| floor.agg.map(|date| (floor.project, date)))
        .collect();
    let mut rows = Vec::new();
    for table in RAW_RETENTION {
        rows.extend(below_floors(client, table, &raw).await?);
    }
    for table in AGG_RETENTION {
        rows.extend(below_floors(client, table, &agg).await?);
    }
    Ok(rows)
}
