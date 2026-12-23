//! Mutation primitives (ADR-0006 §9): one `DELETE IN PARTITION` per partition
//! for every pending project, the property-key `UPDATE` that names the key by
//! hash only (К-32), and the watch over a mutation: done, failed or hung for
//! more than 2 h means `KILL MUTATION` and a fresh one. Every value is a
//! server-side parameter; the table is an `Identifier` from a closed list.
use super::client::{MaintClient, MaintError};
use chrono::{DateTime, NaiveDate, Utc};
use std::collections::BTreeSet;
use uuid::Uuid;

/// A mutation running longer than this is killed and issued again.
pub const HUNG_AFTER: chrono::Duration = chrono::Duration::hours(2);

const DELETE_PROJECTS: &str = include_str!("delete_projects.ch.sql");
const DROP_PROPERTY_KEY: &str = include_str!("drop_property_key.ch.sql");
const MUTATION_IDS: &str = include_str!("mutation_ids.ch.sql");
const MUTATION_STATUS: &str = include_str!("mutation_status.ch.sql");
const KILL_MUTATION: &str = include_str!("kill_mutation.ch.sql");

/// The tables a deletion rewrites (ADR-0006 §9, users.xml `maint`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MaintTable {
    EventsRaw,
    EventsRawStaging,
    Visits,
    AggDay,
    Agg15m,
    AggDimDaily,
    DiagDaily,
    DiagPurge,
    DirtyDays,
    Quarantine,
}

impl MaintTable {
    pub const ALL: [MaintTable; 10] = [
        MaintTable::EventsRaw,
        MaintTable::EventsRawStaging,
        MaintTable::Visits,
        MaintTable::AggDay,
        MaintTable::Agg15m,
        MaintTable::AggDimDaily,
        MaintTable::DiagDaily,
        MaintTable::DiagPurge,
        MaintTable::DirtyDays,
        MaintTable::Quarantine,
    ];

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|table| table.as_str() == name)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            MaintTable::EventsRaw => "events_raw",
            MaintTable::EventsRawStaging => "events_raw_staging",
            MaintTable::Visits => "visits",
            MaintTable::AggDay => "agg_day",
            MaintTable::Agg15m => "agg_15m",
            MaintTable::AggDimDaily => "agg_dim_daily",
            MaintTable::DiagDaily => "diag_daily",
            MaintTable::DiagPurge => "diag_purge",
            MaintTable::DirtyDays => "dirty_days",
            MaintTable::Quarantine => "quarantine",
        }
    }
}

/// The two tables whose rows carry property maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawTable {
    EventsRaw,
    EventsRawStaging,
}

impl From<RawTable> for MaintTable {
    fn from(table: RawTable) -> Self {
        match table {
            RawTable::EventsRaw => MaintTable::EventsRaw,
            RawTable::EventsRawStaging => MaintTable::EventsRawStaging,
        }
    }
}

/// `system.mutations.mutation_id` on its table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mutation {
    pub table: MaintTable,
    pub id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationStatus {
    Done,
    Running {
        created: DateTime<Utc>,
    },
    Failed {
        created: DateTime<Utc>,
    },
    /// No longer in `system.mutations`: killed, or never existed.
    Gone,
}

/// What to do with a mutation now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    Done,
    Wait,
    /// Kill it if it is still there, then issue the same mutation again.
    Retry,
}

/// Failed now, gone without finishing or running past [`HUNG_AFTER`] — retry.
pub fn next(status: MutationStatus, now: DateTime<Utc>) -> Next {
    match status {
        MutationStatus::Done => Next::Done,
        MutationStatus::Running { created } if now - created <= HUNG_AFTER => Next::Wait,
        MutationStatus::Running { .. } | MutationStatus::Failed { .. } | MutationStatus::Gone => {
            Next::Retry
        }
    }
}

/// `ALTER TABLE … DELETE IN PARTITION p WHERE project_id IN (…)`: one
/// mutation per partition for every project pending there.
pub async fn delete_projects(
    client: &MaintClient,
    table: MaintTable,
    partition: NaiveDate,
    projects: &[Uuid],
) -> Result<Mutation, MaintError> {
    let projects = projects.to_vec();
    issue(client, table, |ch| {
        ch.query(DELETE_PROJECTS)
            .param("table", table.as_str())
            .param("partition", partition)
            .param("projects", projects)
    })
    .await
}

/// Drops one key from `properties`, `redacted_keys` and `removed_keys` of a
/// project in one partition. The key is `cityHash64` of its name
/// ([`MaintClient::key_hash`]): the mutation text never holds the name.
pub async fn drop_property_key(
    client: &MaintClient,
    table: RawTable,
    partition: NaiveDate,
    project: Uuid,
    key_hash: u64,
) -> Result<Mutation, MaintError> {
    let table = MaintTable::from(table);
    issue(client, table, |ch| {
        ch.query(DROP_PROPERTY_KEY)
            .param("table", table.as_str())
            .param("partition", partition)
            .param("project", project)
            .param("key_hash", key_hash)
    })
    .await
}

pub async fn status(
    client: &MaintClient,
    mutation: &Mutation,
) -> Result<MutationStatus, MaintError> {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Row {
        is_done: u8,
        failed: bool,
        created: u32,
    }
    let row = client
        .ch()
        .query(MUTATION_STATUS)
        .param("table", mutation.table.as_str())
        .param("id", mutation.id.as_str())
        .fetch_optional::<Row>()
        .await?;
    let Some(row) = row else {
        return Ok(MutationStatus::Gone);
    };
    let created =
        DateTime::from_timestamp(i64::from(row.created), 0).ok_or(MaintError::ClockInvalid)?;
    Ok(match (row.is_done, row.failed) {
        (1, _) => MutationStatus::Done,
        (_, true) => MutationStatus::Failed { created },
        _ => MutationStatus::Running { created },
    })
}

/// `KILL MUTATION … SYNC`; a mutation already gone is not an error.
pub async fn kill(client: &MaintClient, mutation: &Mutation) -> Result<(), MaintError> {
    client
        .ch()
        .query(KILL_MUTATION)
        .param("table", mutation.table.as_str())
        .param("id", mutation.id.as_str())
        .execute()
        .await?;
    Ok(())
}

/// Runs the ALTER and names the mutation it added. ClickHouse returns no id,
/// so the ids of the table are compared before and after; the runner's
/// maintenance lock keeps any other mutation of the table out meanwhile.
pub(super) async fn issue(
    client: &MaintClient,
    table: MaintTable,
    alter: impl FnOnce(&clickhouse::Client) -> clickhouse::query::Query,
) -> Result<Mutation, MaintError> {
    let before = ids(client, table).await?;
    alter(client.ch()).execute().await?;
    let after = ids(client, table).await?;
    let mut added = after.difference(&before);
    match (added.next(), added.next()) {
        (Some(id), None) => Ok(Mutation {
            table,
            id: id.clone(),
        }),
        _ => Err(MaintError::MutationNotIdentified),
    }
}

async fn ids(client: &MaintClient, table: MaintTable) -> Result<BTreeSet<String>, MaintError> {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Row {
        mutation_id: String,
    }
    let rows = client
        .ch()
        .query(MUTATION_IDS)
        .param("table", table.as_str())
        .fetch_all::<Row>()
        .await?;
    Ok(rows.into_iter().map(|row| row.mutation_id).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + seconds, 0).expect("time")
    }

    #[test]
    fn a_mutation_is_retried_when_failed_gone_or_hung() {
        let created = at(0);
        let running = MutationStatus::Running { created };
        assert_eq!(next(MutationStatus::Done, at(10)), Next::Done);
        assert_eq!(next(running, at(2 * 3600)), Next::Wait);
        assert_eq!(next(running, at(2 * 3600 + 1)), Next::Retry);
        assert_eq!(next(MutationStatus::Failed { created }, at(1)), Next::Retry);
        assert_eq!(next(MutationStatus::Gone, at(1)), Next::Retry);
    }

    #[test]
    fn every_table_of_the_maint_grants_is_listed_once() {
        let names: BTreeSet<&str> = MaintTable::ALL.iter().map(|table| table.as_str()).collect();
        assert_eq!(names.len(), MaintTable::ALL.len());
        assert_eq!(
            MaintTable::from(RawTable::EventsRawStaging).as_str(),
            "events_raw_staging"
        );
    }
}
