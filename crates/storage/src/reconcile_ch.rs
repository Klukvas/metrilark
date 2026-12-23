//! ClickHouse + quarantine billable hourly counts for ledger reconcile (3-03 S5).
//!
//! CH user: existing `worker` (model SELECT on `events_raw` / `quarantine`).
//! No new CH role or grant.
//!
//! `events_raw` has no `env_kind`. Production is filtered in Rust against the CP
//! `environment.id` set (`kind = production`, role `ledger_writer`). Quarantine
//! keeps `env_kind = production` in SQL; the same HashSet still drops any row
//! whose `environment_id` is not a production id. The CH query no longer takes
//! `{envs:Array(UUID)}` (URL length / org×env growth).

use crate::clickhouse::AnalyticsHttp;
use chrono::{DateTime, Utc};
use clickhouse::Row;
use metrilark_metering::HourCount;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const LEDGER_BILLABLE_HOURLY: &str =
    include_str!("../../query/src/sql/ledger_billable_hourly.ch.sql");

#[derive(Debug, Clone, Deserialize, Row)]
struct BillableHourRow {
    #[serde(with = "clickhouse::serde::uuid")]
    organization_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    environment_id: Uuid,
    #[serde(with = "clickhouse::serde::chrono::datetime")]
    hour_utc: DateTime<Utc>,
    units: u64,
}

/// Load billable event counts from production `events_raw` ∪ production `quarantine`.
///
/// `production_envs` is the CP list of `environment.id` with `kind = production`
/// (see [`metrilark_metering::list_production_environment_ids`]). Org scope is the
/// `{organization:UUID}` predicate. Rows are filtered in Rust by that set, then
/// folded to `(organization, project, hour)`.
pub async fn fetch_billable_hourly(
    client: &AnalyticsHttp,
    organization_id: Uuid,
    from_hour: DateTime<Utc>,
    to_hour: DateTime<Utc>,
    production_envs: &[Uuid],
) -> Result<Vec<HourCount>, String> {
    let from_s = from_hour.format("%Y-%m-%d %H:%M:%S%.6f").to_string();
    let to_s = to_hour.format("%Y-%m-%d %H:%M:%S%.6f").to_string();
    let billable = "billable";
    let production = "production";
    let tz = "UTC";
    let rows = client
        .query(LEDGER_BILLABLE_HOURLY)
        .param("organization", organization_id)
        .param("from_hour", from_s.as_str())
        .param("to_hour", to_s.as_str())
        .param("tz", tz)
        .param("billable", billable)
        .param("production", production)
        .fetch_all::<BillableHourRow>()
        .await
        .map_err(|e| e.to_string())?;
    let production: HashSet<Uuid> = production_envs.iter().copied().collect();
    Ok(fold_production_billable(rows, &production))
}

fn fold_production_billable(
    rows: Vec<BillableHourRow>,
    production: &HashSet<Uuid>,
) -> Vec<HourCount> {
    let mut folded: HashMap<(Uuid, Uuid, DateTime<Utc>), i64> = HashMap::new();
    for row in rows {
        if !production.contains(&row.environment_id) {
            continue;
        }
        let key = (row.organization_id, row.project_id, row.hour_utc);
        let units = i64::try_from(row.units).unwrap_or(i64::MAX);
        *folded.entry(key).or_insert(0) =
            folded.get(&key).copied().unwrap_or(0).saturating_add(units);
    }
    let mut out: Vec<HourCount> = folded
        .into_iter()
        .map(
            |((organization_id, project_id, hour_utc), units)| HourCount {
                hour_utc,
                organization_id,
                project_id: Some(project_id),
                units,
            },
        )
        .collect();
    out.sort_by_key(|row| (row.hour_utc, row.project_id, row.organization_id));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn row(
        org: Uuid,
        project: Uuid,
        environment: Uuid,
        hour: DateTime<Utc>,
        units: u64,
    ) -> BillableHourRow {
        BillableHourRow {
            organization_id: org,
            project_id: project,
            environment_id: environment,
            hour_utc: hour,
            units,
        }
    }

    #[test]
    fn folds_production_only_and_merges_env_grain() {
        let org = Uuid::from_u128(1);
        let project = Uuid::from_u128(2);
        let prod_a = Uuid::from_u128(10);
        let prod_b = Uuid::from_u128(11);
        let staging = Uuid::from_u128(20);
        let hour = Utc.with_ymd_and_hms(2033, 7, 1, 10, 0, 0).unwrap();
        let production = HashSet::from([prod_a, prod_b]);
        let out = fold_production_billable(
            vec![
                row(org, project, prod_a, hour, 2),
                row(org, project, staging, hour, 9),
                row(org, project, prod_b, hour, 3),
            ],
            &production,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].units, 5);
        assert_eq!(out[0].project_id, Some(project));
    }
}
