//! Reads of the stored aggregates: `agg_day`, `agg_15m`, `agg_dim_daily`
//! and the goal cells of `agg_dim_daily`.

use super::rows::{Agg15mBucket, AggDimCell, GoalAggCell, de_source_class};
use super::{AGG_15M, AGG_DAY, AGG_DIM_DAILY, AGG_DIM_GOALS};
use crate::clickhouse::AnalyticsHttp;
use chrono::{DateTime, NaiveDate, Utc};
use clickhouse::Row;
use metrilark_metrics::{DayTotals, SourceClass};
use serde::Deserialize;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, Deserialize, Row)]
struct AggDayChRow {
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
    visitors: u64,
    visits: u64,
    pageviews: u64,
    events: u64,
    server_events: u64,
    visit_pageviews: u64,
    bounces: u64,
    duration_us: u64,
}

#[derive(Debug, Clone, Deserialize, Row)]
struct Agg15mChRow {
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
    #[serde(with = "clickhouse::serde::chrono::datetime")]
    bucket_utc: DateTime<Utc>,
    pageviews: u64,
    events: u64,
    server_events: u64,
    visits: u64,
    visit_pageviews: u64,
    bounces: u64,
    duration_us: u64,
}

#[derive(Debug, Clone, Deserialize, Row)]
pub(super) struct AggDimChRow {
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
    #[serde(deserialize_with = "de_source_class")]
    source_class: SourceClass,
    value: String,
    events: u64,
    pageviews: u64,
    visits: u64,
    visit_pageviews: u64,
    bounces: u64,
    duration_us: u64,
    visitor_days: u64,
    engaged_ms: u64,
    engaged_pageviews: u64,
}

#[derive(Debug, Clone, Deserialize, Row)]
struct GoalAggChRow {
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
    #[serde(deserialize_with = "de_source_class")]
    source_class: SourceClass,
    value: String,
    events: u64,
    pageviews: u64,
    visitor_days: u64,
    pageview_visitor_days: u64,
}

/// Load `agg_day` totals for an inclusive date range.
pub async fn load_agg_day(
    client: &AnalyticsHttp,
    project: Uuid,
    environment: Uuid,
    generation: u64,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<BTreeMap<NaiveDate, DayTotals>, String> {
    let rows = client
        .query(AGG_DAY)
        .param("project", project)
        .param("environment", environment)
        .param("generation", generation)
        .param("from", from)
        .param("to", to)
        .fetch_all::<AggDayChRow>()
        .await
        .map_err(|e| e.to_string())?;
    let mut out = BTreeMap::new();
    for row in rows {
        out.insert(
            row.analytic_date,
            DayTotals {
                visitors: row.visitors,
                visits: row.visits,
                pageviews: row.pageviews,
                events: row.events,
                server_events: row.server_events,
                visit_pageviews: row.visit_pageviews,
                bounces: row.bounces,
                duration_us: row.duration_us,
            },
        );
    }
    Ok(out)
}

/// Load `agg_15m` buckets for foreign TZ / partial-day until cuts.
pub async fn load_agg_15m(
    client: &AnalyticsHttp,
    project: Uuid,
    environment: Uuid,
    generation: u64,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<Vec<Agg15mBucket>, String> {
    let rows = client
        .query(AGG_15M)
        .param("project", project)
        .param("environment", environment)
        .param("generation", generation)
        .param("from", from)
        .param("to", to)
        .fetch_all::<Agg15mChRow>()
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|row| Agg15mBucket {
            analytic_date: row.analytic_date,
            bucket_utc: row.bucket_utc,
            totals: DayTotals {
                visitors: 0,
                visits: row.visits,
                pageviews: row.pageviews,
                events: row.events,
                server_events: row.server_events,
                visit_pageviews: row.visit_pageviews,
                bounces: row.bounces,
                duration_us: row.duration_us,
            },
        })
        .collect())
}

/// Load `agg_dim_daily` cells for one dimension over an inclusive date range.
pub async fn load_agg_dim(
    client: &AnalyticsHttp,
    project: Uuid,
    environment: Uuid,
    generation: u64,
    from: NaiveDate,
    to: NaiveDate,
    dimension: &str,
) -> Result<Vec<AggDimCell>, String> {
    let rows = client
        .query(AGG_DIM_DAILY)
        .param("project", project)
        .param("environment", environment)
        .param("generation", generation)
        .param("from", from)
        .param("to", to)
        .param("dimension", dimension)
        .fetch_all::<AggDimChRow>()
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|row| AggDimCell {
            analytic_date: row.analytic_date,
            source_class: row.source_class,
            value: row.value,
            events: row.events,
            pageviews: row.pageviews,
            visits: row.visits,
            visit_pageviews: row.visit_pageviews,
            bounces: row.bounces,
            duration_us: row.duration_us,
            visitor_days: row.visitor_days,
            engaged_ms: row.engaged_ms,
            engaged_pageviews: row.engaged_pageviews,
        })
        .collect())
}

/// Load `agg_dim_daily` cells including `source_class` (goals report).
pub async fn load_agg_dim_goals(
    client: &AnalyticsHttp,
    project: Uuid,
    environment: Uuid,
    generation: u64,
    from: NaiveDate,
    to: NaiveDate,
    dimension: &str,
) -> Result<Vec<GoalAggCell>, String> {
    let rows = client
        .query(AGG_DIM_GOALS)
        .param("project", project)
        .param("environment", environment)
        .param("generation", generation)
        .param("from", from)
        .param("to", to)
        .param("dimension", dimension)
        .fetch_all::<GoalAggChRow>()
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|row| GoalAggCell {
            analytic_date: row.analytic_date,
            source_class: row.source_class,
            value: row.value,
            events: row.events,
            pageviews: row.pageviews,
            visitor_days: row.visitor_days,
            pageview_visitor_days: row.pageview_visitor_days,
        })
        .collect())
}
