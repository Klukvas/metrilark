//! Goal cells from raw: by report-timezone dates and by analytic day.

use super::ReportEnvironment;
use super::raw::load_raw_events;
use super::rows::{GoalAggCell, de_bill_class, de_device_type, de_source_class};
use crate::clickhouse::AnalyticsHttp;
use chrono::{DateTime, NaiveDate, Utc};
use clickhouse::Row;
use metrilark_metrics::{
    BillClass, DeviceType, SourceClass, SourceCursor as MetricCursor, build_day,
};
use serde::Deserialize;
use std::collections::BTreeSet;
use uuid::Uuid;

/// Raw events of one report-local date that share every field a goal cell
/// reads (`goal_report_tz.ch.sql`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportTzGoalGroup {
    pub report_date: NaiveDate,
    pub source_class: SourceClass,
    pub name: String,
    pub path: String,
    pub visitor_id: Option<u64>,
    pub device_type: DeviceType,
    pub bill_class: BillClass,
    pub events: u64,
}

#[derive(Debug, Clone, Deserialize, Row)]
struct ReportTzGoalChRow {
    #[serde(with = "clickhouse::serde::chrono::date")]
    report_date: NaiveDate,
    #[serde(deserialize_with = "de_source_class")]
    source_class: SourceClass,
    name: String,
    path: String,
    visitor_id: Option<u64>,
    #[serde(deserialize_with = "de_device_type")]
    device_type: DeviceType,
    #[serde(deserialize_with = "de_bill_class")]
    bill_class: BillClass,
    events: u64,
}

/// `events_raw FINAL` of `[start, end)` grouped by the local date of
/// `accepted_at` in `report_tz` — goal cells of a foreign-timezone report.
/// `analytic_from..=analytic_to` only prunes partitions; it must cover every
/// analytic date the interval can carry.
#[allow(clippy::too_many_arguments)]
pub async fn load_report_tz_goal_groups(
    client: &AnalyticsHttp,
    project: Uuid,
    environment: ReportEnvironment,
    generation: u64,
    report_tz: &str,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    analytic_from: NaiveDate,
    analytic_to: NaiveDate,
) -> Result<Vec<ReportTzGoalGroup>, String> {
    let instant = |at: DateTime<Utc>| at.format("%Y-%m-%d %H:%M:%S%.6f").to_string();
    let start = instant(start);
    let end = instant(end);
    let rows = environment
        .raw
        .goal_report_tz(client)
        .param("project", project)
        .param("environment", environment.id)
        .param("generation", generation)
        .param("report_tz", report_tz)
        .param("from", analytic_from)
        .param("to", analytic_to)
        .param("start", start.as_str())
        .param("end", end.as_str())
        .param("utc", "UTC")
        .fetch_all::<ReportTzGoalChRow>()
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|row| ReportTzGoalGroup {
            report_date: row.report_date,
            source_class: row.source_class,
            name: row.name,
            path: row.path,
            visitor_id: row.visitor_id,
            device_type: row.device_type,
            bill_class: row.bill_class,
            events: row.events,
        })
        .collect())
}

/// Raw-day goal cells via shared F (today / dirty), keeping `source_class`.
#[allow(clippy::too_many_arguments)]
pub async fn load_raw_day_goal_cells(
    client: &AnalyticsHttp,
    project: Uuid,
    environment: ReportEnvironment,
    generation: u64,
    day: NaiveDate,
    dimension: &str,
    hidden_keys: &BTreeSet<&str>,
    accepted_before: Option<DateTime<Utc>>,
) -> Result<Vec<GoalAggCell>, String> {
    let events = load_raw_events(
        client,
        project,
        environment,
        generation,
        day,
        hidden_keys,
        accepted_before,
    )
    .await?;
    let source = MetricCursor {
        epoch: 0,
        txid: 0,
        seq: 0,
    };
    let built = build_day(&events, source, Utc::now());
    Ok(built
        .agg_dim
        .into_iter()
        .filter(|r| r.dimension == dimension)
        .map(|r| GoalAggCell {
            analytic_date: r.analytic_date,
            source_class: r.source_class,
            value: r.value,
            events: r.events,
            pageviews: r.pageviews,
            visitor_days: r.visitor_days,
            pageview_visitor_days: r.pageview_visitor_days,
        })
        .collect())
}
