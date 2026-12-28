//! Raw reads of one analytic day: events, funnel events, F totals and
//! dimension cells.

use super::ReportEnvironment;
use super::rows::{AggDimCell, FunnelChRow, RawChRow};
use crate::clickhouse::AnalyticsHttp;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::{
    DayTotals, FunnelEvent, RawEvent, SourceCursor as MetricCursor, build_day, strip_deleted_keys,
};
use std::collections::BTreeSet;
use uuid::Uuid;

/// Load one analytic day's `events_raw FINAL` rows (optional `accepted_at` cut).
///
/// Used by overview/breakdown/goals F — no silent row limit (ADR-0006 §7).
pub async fn load_raw_events(
    client: &AnalyticsHttp,
    project: Uuid,
    environment: ReportEnvironment,
    generation: u64,
    day: NaiveDate,
    hidden_keys: &BTreeSet<&str>,
    accepted_before: Option<DateTime<Utc>>,
) -> Result<Vec<RawEvent>, String> {
    let rows = environment
        .raw
        .raw_day(client)
        .param("project", project)
        .param("environment", environment.id)
        .param("generation", generation)
        .param("day", day)
        .fetch_all::<RawChRow>()
        .await
        .map_err(|e| e.to_string())?;
    let mut events: Vec<RawEvent> = rows
        .into_iter()
        .map(RawEvent::from)
        .map(|e| strip_deleted_keys(e, hidden_keys))
        .collect();
    if let Some(cut) = accepted_before {
        events.retain(|e| e.accepted_at < cut);
    }
    Ok(events)
}

/// Load one analytic day of `events_raw FINAL` in the narrow funnel projection
/// (3-05 S4), optional `accepted_at` cut. No properties are read, so the
/// deletion registry has nothing to strip. The caller checks the raw budget
/// before the first day is read (ADR-0006 §7).
pub async fn load_funnel_events(
    client: &AnalyticsHttp,
    project: Uuid,
    environment: ReportEnvironment,
    generation: u64,
    day: NaiveDate,
    accepted_before: Option<DateTime<Utc>>,
) -> Result<Vec<FunnelEvent>, String> {
    let rows = environment
        .raw
        .funnel_day(client)
        .param("project", project)
        .param("environment", environment.id)
        .param("generation", generation)
        .param("day", day)
        .fetch_all::<FunnelChRow>()
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(FunnelEvent::from)
        .filter(|e| accepted_before.is_none_or(|cut| e.accepted_at < cut))
        .collect())
}

/// Load raw events for one analytic day and run shared F (optional `accepted_at` cut).
pub async fn load_raw_day_totals(
    client: &AnalyticsHttp,
    project: Uuid,
    environment: ReportEnvironment,
    generation: u64,
    day: NaiveDate,
    hidden_keys: &BTreeSet<&str>,
    accepted_before: Option<DateTime<Utc>>,
) -> Result<DayTotals, String> {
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
        .agg_day
        .map(|a| DayTotals::from_agg_day(&a))
        .unwrap_or_default())
}

/// Load raw events for one whole analytic day, run shared F, return dim
/// cells for `dimension`. A cut day is read through the report population
/// (query `population`), which keeps the whole day's v′.
pub async fn load_raw_day_dim(
    client: &AnalyticsHttp,
    project: Uuid,
    environment: ReportEnvironment,
    generation: u64,
    day: NaiveDate,
    dimension: &str,
    hidden_keys: &BTreeSet<&str>,
) -> Result<Vec<AggDimCell>, String> {
    let events = load_raw_events(
        client,
        project,
        environment,
        generation,
        day,
        hidden_keys,
        None,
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
        .map(|r| AggDimCell {
            analytic_date: r.analytic_date,
            source_class: r.source_class,
            value: r.value,
            events: r.events,
            pageviews: r.pageviews,
            visits: r.visits,
            visit_pageviews: r.visit_pageviews,
            bounces: r.bounces,
            duration_us: r.duration_us,
            visitor_days: r.visitor_days,
            engaged_ms: r.engaged_ms,
            engaged_pageviews: r.engaged_pageviews,
        })
        .collect())
}
