//! Read-only ClickHouse reads of `getRealtimeReport` (3-10 S6): the
//! worker's watermark, the window's metric pageviews and the visitor-day
//! events of their visitors. Rows go through the same `RawChRow` → `RawEvent`
//! mapping as every raw report read; the templates leave the property
//! columns empty (realtime shows path and visit source only).
//!
//! Both reads are bounded on the ClickHouse side ([`RealtimeLimits`]): an
//! answer that would outgrow them is an error, never a partial answer. The
//! visitor read derives its visitors and days from the window inside the
//! query, so the request carries no id list whatever the traffic.

use crate::clickhouse::AnalyticsHttp;
use crate::report_ch::{CHECKPOINT, CheckpointRow, RawChRow, RawTable, ReportEnvironment};
use crate::report_ch_error::ReportReadError;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::RawEvent;
use uuid::Uuid;

/// The four realtime templates: the one copy runtime reads and tests check.
pub const REALTIME_WINDOW: &str = include_str!("../../query/src/sql/realtime_window.ch.sql");
pub const REALTIME_WINDOW_STAGING: &str =
    include_str!("../../query/src/sql/realtime_window_staging.ch.sql");
pub const REALTIME_VISITORS: &str = include_str!("../../query/src/sql/realtime_visitors.ch.sql");
pub const REALTIME_VISITORS_STAGING: &str =
    include_str!("../../query/src/sql/realtime_visitors_staging.ch.sql");

/// The realtime population: metric browser pageviews (metrics.md
/// «Realtime», состав — as `is_metric_event` and `is_pageview_event`).
const PAGEVIEW: &str = "pageview";
const PUBLIC_BROWSER: &str = "public_browser";
const BOT_DEVICE: &str = "bot";
const DIAGNOSTIC_BILL: &str = "diagnostic";

/// ClickHouse-side caps of one realtime read (`max_result_rows` and the
/// `IN` sets with `throw`, `max_execution_time`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RealtimeLimits {
    pub max_rows: u64,
    pub max_seconds: u64,
}

impl RealtimeLimits {
    /// Half a million narrow rows stay well inside the API's memory; five
    /// seconds leave the 10 s report timeout room for the rest of the call.
    pub const DEFAULT: Self = Self {
        max_rows: 500_000,
        max_seconds: 5,
    };
}

/// Which project, environment and generation a read is about.
#[derive(Debug, Clone, Copy)]
pub struct RealtimeScope {
    pub project: Uuid,
    pub environment: ReportEnvironment,
    pub generation: u64,
}

/// The window `[start, end)` and the analytic dates that prune it.
#[derive(Debug, Clone, Copy)]
pub struct RealtimeSpan {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub first_day: NaiveDate,
    pub last_day: NaiveDate,
}

fn instant(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

fn window_query(table: RawTable, client: &AnalyticsHttp) -> clickhouse::query::Query {
    // `.query(` takes the template constant itself (ch-templates lint).
    match table {
        RawTable::Production => client.query(REALTIME_WINDOW),
        RawTable::Staging => client.query(REALTIME_WINDOW_STAGING),
    }
}

fn visitors_query(table: RawTable, client: &AnalyticsHttp) -> clickhouse::query::Query {
    match table {
        RawTable::Production => client.query(REALTIME_VISITORS),
        RawTable::Staging => client.query(REALTIME_VISITORS_STAGING),
    }
}

/// Scope, window predicate and caps shared by both reads.
fn bounded(
    query: clickhouse::query::Query,
    scope: RealtimeScope,
    span: RealtimeSpan,
    limits: RealtimeLimits,
) -> clickhouse::query::Query {
    let max_rows = limits.max_rows.to_string();
    query
        .param("project", scope.project)
        .param("environment", scope.environment.id)
        .param("generation", scope.generation)
        .param("from", span.first_day)
        .param("to", span.last_day)
        .param("start", instant(span.start).as_str())
        .param("end", instant(span.end).as_str())
        .param("utc", "UTC")
        .param("source_class", PUBLIC_BROWSER)
        .param("name", PAGEVIEW)
        .param("bot", BOT_DEVICE)
        .param("diagnostic", DIAGNOSTIC_BILL)
        .with_setting("max_result_rows", max_rows.as_str())
        .with_setting("result_overflow_mode", "throw")
        .with_setting("max_rows_in_set", max_rows.as_str())
        .with_setting("set_overflow_mode", "throw")
        .with_setting("max_execution_time", limits.max_seconds.to_string())
}

/// A failed realtime read: the shared bounded-read error of reports.
pub type RealtimeReadError = ReportReadError;

fn to_events(rows: Vec<RawChRow>) -> Vec<RawEvent> {
    rows.into_iter().map(RawEvent::from).collect()
}

/// The worker's `processed_until`; none before its first checkpoint.
pub async fn load_watermark(
    client: &AnalyticsHttp,
    stream: &str,
) -> Result<Option<DateTime<Utc>>, RealtimeReadError> {
    let row = client
        .query(CHECKPOINT)
        .param("stream", stream)
        .fetch_optional::<CheckpointRow>()
        .await?;
    Ok(row.map(|r| r.processed_until))
}

/// Metric browser pageviews accepted in the window.
pub async fn load_window_pageviews(
    client: &AnalyticsHttp,
    scope: RealtimeScope,
    span: RealtimeSpan,
    limits: RealtimeLimits,
) -> Result<Vec<RawEvent>, RealtimeReadError> {
    let rows = bounded(
        window_query(scope.environment.raw, client),
        scope,
        span,
        limits,
    )
    .fetch_all::<RawChRow>()
    .await?;
    Ok(to_events(rows))
}

/// Every event of the visitor-days of the window's visitors accepted
/// before `cutoff` (the watermark): F builds their visits for the source
/// of each window pageview.
pub async fn load_visitor_days(
    client: &AnalyticsHttp,
    scope: RealtimeScope,
    span: RealtimeSpan,
    cutoff: DateTime<Utc>,
    limits: RealtimeLimits,
) -> Result<Vec<RawEvent>, RealtimeReadError> {
    let rows = bounded(
        visitors_query(scope.environment.raw, client),
        scope,
        span,
        limits,
    )
    .param("cutoff", instant(cutoff).as_str())
    .fetch_all::<RawChRow>()
    .await?;
    Ok(to_events(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW_DAY: &str = include_str!("../../query/src/sql/raw_day.ch.sql");
    const WIDE: [&str; 4] = [
        "properties",
        "redacted_rules",
        "redacted_keys",
        "removed_keys",
    ];

    fn projection(sql: &str) -> Vec<&str> {
        let select = sql.split("FROM events_raw").next().expect("select");
        let select = select.split("SELECT").nth(1).expect("columns");
        select
            .split(",\n")
            .map(|column| column.trim().rsplit(' ').next().expect("name"))
            .collect()
    }

    #[test]
    fn staging_twins_differ_only_in_the_raw_table() {
        for (production, staging) in [
            (REALTIME_WINDOW, REALTIME_WINDOW_STAGING),
            (REALTIME_VISITORS, REALTIME_VISITORS_STAGING),
        ] {
            assert!(!production.contains("events_raw_staging"));
            assert_eq!(
                production.replace("FROM events_raw FINAL", "FROM events_raw_staging FINAL"),
                staging
            );
        }
    }

    #[test]
    fn templates_read_the_raw_day_columns_with_properties_left_empty() {
        let raw_day = projection(RAW_DAY);
        for sql in [REALTIME_WINDOW, REALTIME_VISITORS] {
            assert_eq!(
                projection(sql),
                raw_day,
                "same names, same order as RawChRow"
            );
            for column in WIDE {
                assert!(
                    sql.contains(&format!(") AS {column},")),
                    "{column} is an empty constant, not read"
                );
            }
        }
    }

    #[test]
    fn templates_are_scoped_and_carry_no_id_list() {
        for sql in [REALTIME_WINDOW, REALTIME_VISITORS] {
            for param in [
                "{project:UUID}",
                "{environment:UUID}",
                "{generation:UInt64}",
                "{start:String}",
                "{end:String}",
                "{bot:String}",
                "{diagnostic:String}",
            ] {
                assert!(sql.contains(param), "{param}");
            }
            assert!(!sql.contains(":Array("), "no list travels in the request");
            assert!(!sql.contains('?'));
            assert!(sql.contains("do_not_merge_across_partitions_select_final = 1"));
        }
        assert!(REALTIME_VISITORS.contains("visitor_id IN ("));
        assert!(REALTIME_VISITORS.contains("analytic_date IN ("));
        assert!(REALTIME_VISITORS.contains("{cutoff:String}"));
    }
}
