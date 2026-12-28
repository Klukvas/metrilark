//! Read-only ClickHouse lookups for report day routing (query_ro / 3-04 S2–S3).

mod aggregates;
mod facts;
mod goals;
mod raw;
mod rows;

use crate::clickhouse::AnalyticsHttp;
pub use aggregates::{load_agg_15m, load_agg_day, load_agg_dim, load_agg_dim_goals};
pub(crate) use facts::CheckpointRow;
pub use facts::load_day_facts;
pub use goals::{ReportTzGoalGroup, load_raw_day_goal_cells, load_report_tz_goal_groups};
pub use raw::{load_funnel_events, load_raw_day_dim, load_raw_day_totals, load_raw_events};
pub use rows::{Agg15mBucket, AggDimCell, GoalAggCell};
pub(crate) use rows::{RawChRow, de_source_class};
use uuid::Uuid;

/// Cursor tuple compared as `(epoch, txid, seq)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceCursor {
    pub epoch: u32,
    pub txid: u64,
    pub seq: i64,
}

/// Marker already present in `agg_day`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AggDayMarker {
    pub metrics_v: u16,
    pub source: SourceCursor,
    pub events: u64,
}

/// Facts for one analytic day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DayFacts {
    pub marker: Option<AggDayMarker>,
    pub max_dirty: Option<SourceCursor>,
}

const DAY_MARKERS: &str = include_str!("../../query/src/sql/day_markers.ch.sql");
const DIRTY_CURSORS: &str = include_str!("../../query/src/sql/dirty_cursors.ch.sql");
pub(crate) const CHECKPOINT: &str = include_str!("../../query/src/sql/checkpoint.ch.sql");
const AGG_DAY: &str = include_str!("../../query/src/sql/agg_day.ch.sql");
const AGG_15M: &str = include_str!("../../query/src/sql/agg_15m.ch.sql");
const AGG_DIM_DAILY: &str = include_str!("../../query/src/sql/agg_dim_daily.ch.sql");
const AGG_DIM_GOALS: &str = include_str!("../../query/src/sql/agg_dim_goals.ch.sql");
const RAW_DAY: &str = include_str!("../../query/src/sql/raw_day.ch.sql");
const FUNNEL_DAY: &str = include_str!("../../query/src/sql/funnel_day.ch.sql");
const GOAL_REPORT_TZ: &str = include_str!("../../query/src/sql/goal_report_tz.ch.sql");
const RAW_DAY_STAGING: &str = include_str!("../../query/src/sql/raw_day_staging.ch.sql");
const FUNNEL_DAY_STAGING: &str = include_str!("../../query/src/sql/funnel_day_staging.ch.sql");
const GOAL_REPORT_TZ_STAGING: &str =
    include_str!("../../query/src/sql/goal_report_tz_staging.ch.sql");

/// The raw table a report environment reads (ADR-0006): production rows in
/// `events_raw`, staging rows and diagnostics in `events_raw_staging`. A
/// table name is not a query parameter, so each table has its own template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawTable {
    Production,
    Staging,
}

impl RawTable {
    /// The table of `query.environment` (`production` or `staging`).
    pub fn of_environment(environment: &str) -> Option<Self> {
        match environment {
            "production" => Some(Self::Production),
            "staging" => Some(Self::Staging),
            _ => None,
        }
    }

    // `.query(` takes the template constant itself (ch-templates lint).
    fn raw_day(self, client: &AnalyticsHttp) -> clickhouse::query::Query {
        match self {
            Self::Production => client.query(RAW_DAY),
            Self::Staging => client.query(RAW_DAY_STAGING),
        }
    }

    fn funnel_day(self, client: &AnalyticsHttp) -> clickhouse::query::Query {
        match self {
            Self::Production => client.query(FUNNEL_DAY),
            Self::Staging => client.query(FUNNEL_DAY_STAGING),
        }
    }

    fn goal_report_tz(self, client: &AnalyticsHttp) -> clickhouse::query::Query {
        match self {
            Self::Production => client.query(GOAL_REPORT_TZ),
            Self::Staging => client.query(GOAL_REPORT_TZ_STAGING),
        }
    }
}

/// A report's environment: its id for every read, its table for raw reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReportEnvironment {
    pub id: Uuid,
    pub raw: RawTable,
}

const PING: &str = include_str!("../../query/src/sql/ping.ch.sql");

/// Connectivity probe for the report-path client.
pub async fn ping(client: &AnalyticsHttp) -> Result<(), String> {
    client
        .query(PING)
        .execute()
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::RawTable;
    use super::aggregates::AggDimChRow;
    use super::rows::RawChRow;
    use clickhouse::Row;

    /// Column names of a template's `SELECT` list, in order.
    fn projection(sql: &str) -> Vec<&str> {
        let list = sql.split("\nFROM ").next().expect("columns");
        let list = list.trim_start_matches("SELECT");
        list.split(',').map(str::trim).collect()
    }

    /// RowBinary carries no names: a column out of place is read as another.
    #[test]
    fn templates_select_the_columns_of_their_row_in_order() {
        assert_eq!(projection(super::AGG_DIM_DAILY), AggDimChRow::COLUMN_NAMES);
        assert_eq!(projection(super::RAW_DAY), RawChRow::COLUMN_NAMES);
        assert_eq!(projection(super::RAW_DAY_STAGING), RawChRow::COLUMN_NAMES);
    }

    #[test]
    fn each_report_environment_reads_its_own_raw_table() {
        assert_eq!(
            RawTable::of_environment("production"),
            Some(RawTable::Production)
        );
        assert_eq!(RawTable::of_environment("staging"), Some(RawTable::Staging));
        assert_eq!(RawTable::of_environment("preview"), None);
    }
}
