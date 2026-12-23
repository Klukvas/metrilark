//! ADR-0008 п. 14 step 13 (ADR-0006 §10 step 9): both floors of each project
//! from what ClickHouse actually holds, and the staging floor marked unknown.
//!
//! `raw_floor_date` is the earliest `events_raw` partition holding the
//! project, `agg_floor_date` the earliest `agg_day` one: when the control
//! plane is older than ClickHouse, reports would otherwise read days from an
//! empty raw and show false zeros. A project with no rows in a table keeps
//! its stored floor for it. The nightly jobs only raise them afterwards.
//! The control-plane write is `cp_restore::floors` (role `cp_restore`).
//!
//! The staging floor lives in `staging_raw_floor`, restored as of the copy,
//! while `system.part_log` is not restored at all: one row with
//! `unknown_since` = now (ADR-0006, addendum 3-10 S10c) makes staging days
//! before `today − 6` refuse until a drop is observed after it.
use super::ChRestoreError;
use chrono::NaiveDate;
use clickhouse::Client;
use std::collections::BTreeMap;
use uuid::Uuid;

const FLOOR_RAW: &str = include_str!("floor_raw.ch.sql");
const FLOOR_AGG: &str = include_str!("floor_agg.ch.sql");
const STAGING_UNKNOWN: &str = include_str!("staging_unknown.ch.sql");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectFloors {
    pub project_id: Uuid,
    pub raw_floor_date: Option<NaiveDate>,
    pub agg_floor_date: Option<NaiveDate>,
}

#[derive(clickhouse::Row, serde::Deserialize)]
struct Floor {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    #[serde(with = "clickhouse::serde::chrono::date")]
    floor: NaiveDate,
}

fn floors_of(rows: Vec<Floor>) -> Vec<(Uuid, NaiveDate)> {
    rows.into_iter()
        .map(|row| (row.project_id, row.floor))
        .collect()
}

fn entry(floors: &mut BTreeMap<Uuid, ProjectFloors>, project_id: Uuid) -> &mut ProjectFloors {
    floors.entry(project_id).or_insert(ProjectFloors {
        project_id,
        raw_floor_date: None,
        agg_floor_date: None,
    })
}

/// One entry per project present in either table.
pub fn merge_floors(raw: &[(Uuid, NaiveDate)], agg: &[(Uuid, NaiveDate)]) -> Vec<ProjectFloors> {
    let mut floors = BTreeMap::new();
    for (project, day) in raw {
        entry(&mut floors, *project).raw_floor_date = Some(*day);
    }
    for (project, day) in agg {
        entry(&mut floors, *project).agg_floor_date = Some(*day);
    }
    floors.into_values().collect()
}

pub async fn actual_floors(client: &Client) -> Result<Vec<ProjectFloors>, ChRestoreError> {
    let raw = floors_of(client.query(FLOOR_RAW).fetch_all::<Floor>().await?);
    let agg = floors_of(client.query(FLOOR_AGG).fetch_all::<Floor>().await?);
    Ok(merge_floors(&raw, &agg))
}

/// Appends the `unknown_since` row under `metrilark`, on ClickHouse's clock.
pub async fn mark_staging_floor_unknown(client: &Client) -> Result<(), ChRestoreError> {
    client.query(STAGING_UNKNOWN).execute().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(n: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, n).expect("date")
    }

    #[test]
    fn restore_step13_floors_follow_each_table() {
        let (a, b, c) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let floors = merge_floors(&[(a, day(3)), (b, day(5))], &[(a, day(1)), (c, day(9))]);
        assert_eq!(
            floors,
            vec![
                ProjectFloors {
                    project_id: a,
                    raw_floor_date: Some(day(3)),
                    agg_floor_date: Some(day(1))
                },
                ProjectFloors {
                    project_id: b,
                    raw_floor_date: Some(day(5)),
                    agg_floor_date: None
                },
                ProjectFloors {
                    project_id: c,
                    raw_floor_date: None,
                    agg_floor_date: Some(day(9))
                },
            ]
        );
    }
}
