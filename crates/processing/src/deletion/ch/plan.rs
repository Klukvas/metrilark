//! The order of one batch's project and retention mutations (ADR-0007
//! п. 8): one per table and partition for every pending project there,
//! deletions by the age of `fence_ack`, then retention only.
use super::mutation::MaintTable;
use super::partitions::PartitionRows;
use super::queue::PurgeTarget;
use chrono::{DateTime, NaiveDate, Utc};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use uuid::Uuid;

/// Partitions with rows of the purge targets and below retention floors.
#[derive(Debug, Default)]
pub struct Rows {
    pub purge: Vec<PartitionRows>,
    pub retention: Vec<PartitionRows>,
}

/// One mutation to issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub table: MaintTable,
    pub partition: NaiveDate,
    pub projects: Vec<Uuid>,
}

/// A partition's oldest deletion ack (None: retention only) and its projects.
type Pending = (Option<DateTime<Utc>>, BTreeSet<Uuid>);

/// One mutation per table and partition for every project with rows there;
/// partitions holding a deletion first, oldest `fence_ack` first, then
/// retention only; partitions rewritten this window are skipped.
pub fn plan(
    targets: &[PurgeTarget],
    rows: &Rows,
    skip: &HashSet<(MaintTable, NaiveDate)>,
    limit: usize,
) -> Vec<Planned> {
    let acked: HashMap<Uuid, DateTime<Utc>> = targets
        .iter()
        .flat_map(|target| target.projects.iter().map(|p| (*p, target.acked_at)))
        .collect();
    let mut merged: BTreeMap<(MaintTable, NaiveDate), Pending> = BTreeMap::new();
    for part in rows.purge.iter().chain(&rows.retention) {
        let entry = merged.entry((part.table, part.partition)).or_default();
        for project in &part.projects {
            entry.1.insert(*project);
            if let Some(at) = acked.get(project) {
                entry.0 = Some(entry.0.map_or(*at, |oldest| oldest.min(*at)));
            }
        }
    }
    let mut ordered: Vec<_> = merged
        .into_iter()
        .filter(|(key, _)| !skip.contains(key))
        .collect();
    // Deletions (Some) before retention (None), oldest ack first.
    ordered.sort_by_key(|((table, partition), (acked, _))| {
        (acked.is_none(), *acked, *table, *partition)
    });
    ordered
        .into_iter()
        .take(limit)
        .map(|((table, partition), (_, projects))| Planned {
            table,
            partition,
            projects: projects.into_iter().collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(n: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2090, 1, n).unwrap()
    }

    fn part(table: MaintTable, n: u32, projects: &[Uuid]) -> PartitionRows {
        PartitionRows {
            table,
            partition: day(n),
            projects: projects.to_vec(),
        }
    }

    #[test]
    fn one_mutation_per_partition_deletions_by_ack_age_then_retention() {
        let (old, young, trial) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let at = |s: i64| DateTime::from_timestamp(1_800_000_000 + s, 0).unwrap();
        let targets = [
            PurgeTarget {
                job: Uuid::from_u128(10),
                projects: vec![young],
                acked_at: at(50),
            },
            PurgeTarget {
                job: Uuid::from_u128(11),
                projects: vec![old],
                acked_at: at(0),
            },
        ];
        let rows = Rows {
            purge: vec![
                part(MaintTable::Visits, 1, &[young]),
                part(MaintTable::Visits, 2, &[old, young]),
                part(MaintTable::EventsRaw, 3, &[young]),
            ],
            retention: vec![
                part(MaintTable::Visits, 1, &[trial]),
                part(MaintTable::AggDay, 1, &[trial]),
            ],
        };
        let planned = plan(&targets, &rows, &HashSet::new(), 10);
        let keys: Vec<_> = planned.iter().map(|p| (p.table, p.partition)).collect();
        assert_eq!(
            keys,
            vec![
                (MaintTable::Visits, day(2)),
                (MaintTable::EventsRaw, day(3)),
                (MaintTable::Visits, day(1)),
                (MaintTable::AggDay, day(1)),
            ]
        );
        assert_eq!(
            planned[0].projects,
            vec![old, young],
            "both deletions in one mutation"
        );
        assert_eq!(
            planned[2].projects,
            vec![young, trial],
            "retention joins the same partition"
        );

        let skip = HashSet::from([(MaintTable::Visits, day(2))]);
        let later = plan(&targets, &rows, &skip, 2);
        assert_eq!(later.len(), 2, "the batch limit holds");
        assert_eq!(
            (later[0].table, later[0].partition),
            (MaintTable::EventsRaw, day(3))
        );
    }
}
