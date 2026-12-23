//! The staging raw floor's ClickHouse reads (4-07 S20; ADR-0006, «Дополнение
//! 3-10 S10c»): the newest TTL drop of `events_raw_staging` in
//! `system.part_log`, and the floors kept in `staging_raw_floor`. `query_ro`
//! reads both for staging reports; `maint` reads the drop once a day and
//! keeps it (`metrilark_processing::staging_floor`).
use crate::report_ch_error::ReportReadError;
use chrono::{DateTime, Days, NaiveDate, Utc};
use clickhouse::{Client, Row};
use serde::Deserialize;

const DROPS: &str = include_str!("../../query/src/sql/staging_floor_drops.ch.sql");
const KEPT: &str = include_str!("../../query/src/sql/staging_floor_kept.ch.sql");

/// The table whose TTL drops make the floor.
pub const STAGING_RAW_TABLE: &str = "events_raw_staging";
/// How ClickHouse 26.8 logs a TTL drop in `part_log`: a merge whose reason
/// is TTL. `ttl_only_drop_parts = 1` drops whole parts (`TTLDropMerge`); a
/// row-level TTL merge (`TTLDeleteMerge`) deletes rows of the day just as
/// well, so a partly dropped day refuses rather than answering short. The
/// live test `staging_floor_from_part_log_ttl_drop` pins the shape.
pub const TTL_DROP_EVENT: &str = "MergeParts";
pub const TTL_DROP_REASONS: [&str; 2] = ["TTLDropMerge", "TTLDeleteMerge"];
/// `system.part_log` is created at its first flush: until then there is no
/// table and, by construction, no drop in it.
const UNKNOWN_TABLE: &str = "clickhouse.code_60";

/// A floor and when ClickHouse dropped the day before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FloorSeen {
    pub floor: NaiveDate,
    pub observed_at: DateTime<Utc>,
}

/// Everything a staging report's floor depends on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StagingFloorRead {
    pub dropped: Option<FloorSeen>,
    pub kept: Option<FloorSeen>,
    pub unknown_since: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize, Row)]
struct DropsRow {
    partition_id: Option<String>,
    #[serde(with = "clickhouse::serde::chrono::datetime::option")]
    observed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize, Row)]
struct KeptRow {
    #[serde(with = "clickhouse::serde::chrono::date::option")]
    kept_floor_date: Option<NaiveDate>,
    #[serde(with = "clickhouse::serde::chrono::datetime::option")]
    kept_observed_at: Option<DateTime<Utc>>,
    #[serde(with = "clickhouse::serde::chrono::datetime::option")]
    last_unknown_since: Option<DateTime<Utc>>,
}

/// The day after a dropped `PARTITION BY analytic_date` partition, whose id
/// is `YYYYMMDD`.
fn floor_after_partition(partition_id: &str) -> Option<NaiveDate> {
    if partition_id.len() != 8 || !partition_id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    NaiveDate::parse_from_str(partition_id, "%Y%m%d")
        .ok()?
        .checked_add_days(Days::new(1))
}

fn invalid_partition() -> ReportReadError {
    ReportReadError {
        cause: "staging_floor.partition_id".to_owned(),
    }
}

/// The newest TTL drop of a staging partition, under `query_ro` or `maint`.
pub async fn newest_ttl_drop(client: &Client) -> Result<Option<FloorSeen>, ReportReadError> {
    let row = client
        .query(DROPS)
        .param("table", STAGING_RAW_TABLE)
        .param("event_type", TTL_DROP_EVENT)
        .param("reasons", TTL_DROP_REASONS.to_vec())
        .fetch_one::<DropsRow>()
        .await
        .map_err(ReportReadError::from);
    let row = match row {
        Ok(row) => row,
        Err(error) if error.cause == UNKNOWN_TABLE => return Ok(None),
        Err(error) => return Err(error),
    };
    match (row.partition_id, row.observed_at) {
        (Some(partition_id), Some(observed_at)) => {
            let floor = floor_after_partition(&partition_id).ok_or_else(invalid_partition)?;
            Ok(Some(FloorSeen { floor, observed_at }))
        }
        _ => Ok(None),
    }
}

/// The staging floor's facts for a staging report (`query_ro`).
pub async fn load_staging_floor(client: &Client) -> Result<StagingFloorRead, ReportReadError> {
    let dropped = newest_ttl_drop(client).await?;
    let kept = client.query(KEPT).fetch_one::<KeptRow>().await?;
    Ok(StagingFloorRead {
        dropped,
        kept: kept
            .kept_floor_date
            .zip(kept.kept_observed_at)
            .map(|(floor, observed_at)| FloorSeen { floor, observed_at }),
        unknown_since: kept.last_unknown_since,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_partition_floors_the_next_day() {
        let next = NaiveDate::from_ymd_opt(2027, 3, 1);
        assert_eq!(floor_after_partition("20270228"), next);
        for bad in ["", "2027022", "202702288", "2027-02-28", "20271340", "all"] {
            assert_eq!(floor_after_partition(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_drop_shape_matches_the_template_parameters() {
        assert!(DROPS.contains("{table:String}"));
        assert!(DROPS.contains("{event_type:String}"));
        assert!(DROPS.contains("{reasons:Array(String)}"));
        assert!(KEPT.contains("FROM staging_raw_floor"));
        assert_eq!(STAGING_RAW_TABLE, "events_raw_staging");
    }
}
