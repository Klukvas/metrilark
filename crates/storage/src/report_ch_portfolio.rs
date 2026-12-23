//! Read-only ClickHouse reads of `getPortfolioReport` (3-10 S7): the day
//! markers, dirty cursors, counters and primary-goal cells of every active
//! project in one read each. The raw days are counted in
//! [`crate::report_ch_portfolio_raw`].
//!
//! Every read is bounded on the ClickHouse side ([`PortfolioLimits`]): an
//! answer that would outgrow the caps is an error, never a partial answer.
//! The project list travels as one bounded `Array(Tuple(…))` parameter —
//! at most [`MAX_PORTFOLIO_PROJECTS`] entries, the organization's limit,
//! never a list taken from the request.

use crate::clickhouse::AnalyticsHttp;
use crate::report_ch::{AggDayMarker, DayFacts, GoalAggCell, SourceCursor, de_source_class};
use crate::report_ch_error::ReportReadError;
use chrono::NaiveDate;
use clickhouse::Row;
use metrilark_metrics::{DayTotals, SourceClass};
use serde::Deserialize;
use std::collections::BTreeMap;
use uuid::Uuid;

/// The portfolio templates: the one copy runtime reads and tests check.
pub const PORTFOLIO_DAY_MARKERS: &str =
    include_str!("../../query/src/sql/portfolio_day_markers.ch.sql");
pub const PORTFOLIO_DIRTY_CURSORS: &str =
    include_str!("../../query/src/sql/portfolio_dirty_cursors.ch.sql");
pub const PORTFOLIO_AGG_DAY: &str = include_str!("../../query/src/sql/portfolio_agg_day.ch.sql");
pub const PORTFOLIO_GOAL_CELLS: &str =
    include_str!("../../query/src/sql/portfolio_goal_cells.ch.sql");

/// Projects of one organization a portfolio reads at most: the creation
/// limit of non-deleted projects (`creation_limits`), so the scope list a
/// read carries is bounded whatever the request.
pub const MAX_PORTFOLIO_PROJECTS: usize = 100;

/// ClickHouse-side caps of one portfolio read (`max_result_rows` and the
/// `IN` sets with `throw`, `max_execution_time`), and the budget all raw
/// reads of one portfolio share (review M1 b, decision S7-11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortfolioLimits {
    pub max_rows: u64,
    pub max_seconds: u64,
    /// Raw rows the raw reads of one portfolio may count together.
    pub max_raw_rows: u64,
    /// Wall-clock seconds the raw reads of one portfolio may take together.
    pub max_raw_seconds: u64,
}

impl PortfolioLimits {
    /// 100 projects × both sides of a 762-day period is about 150 000 day
    /// rows; half a million leaves room for the value groups of a goal.
    /// Five seconds per read leave the report timeout room for the rest of
    /// the call. The raw days of one portfolio — today and the paired
    /// «today» of every project, dirty days — may count ten million rows
    /// in five seconds together; past either, the whole portfolio is 503
    /// (the ceiling recorded in decision S7-11 and the stage-4 load test).
    pub const DEFAULT: Self = Self {
        max_rows: 500_000,
        max_seconds: 5,
        max_raw_rows: 10_000_000,
        max_raw_seconds: 5,
    };
}

/// Which project, environment and generation a read is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortfolioScope {
    pub project: Uuid,
    pub environment: Uuid,
    pub generation: u64,
}

/// The cell of one project's primary goal (`GoalDimKey`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortfolioGoal {
    pub scope: PortfolioScope,
    pub dimension: &'static str,
    pub source_class: &'static str,
    pub value: String,
}

/// The inclusive analytic dates every read is pruned to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortfolioDates {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

#[derive(Debug, Clone, Deserialize, Row)]
struct MarkerRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
    metrics_v: u16,
    source_epoch: u32,
    source_txid: u64,
    source_seq: i64,
    events: u64,
}

#[derive(Debug, Clone, Deserialize, Row)]
struct DirtyRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
    journal_epoch: u32,
    journal_txid: u64,
    journal_seq: i64,
}

#[derive(Debug, Clone, Deserialize, Row)]
struct CountersRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
    visitors: u64,
    pageviews: u64,
    events: u64,
    server_events: u64,
}

#[derive(Debug, Clone, Deserialize, Row)]
struct GoalCellRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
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

/// Per project, per analytic date.
pub type ByProject<T> = BTreeMap<Uuid, BTreeMap<NaiveDate, T>>;

/// Dates and caps shared by every portfolio read.
pub(crate) fn bounded(
    query: clickhouse::query::Query,
    dates: PortfolioDates,
    limits: PortfolioLimits,
) -> clickhouse::query::Query {
    let max_rows = limits.max_rows.to_string();
    query
        .param("from", dates.from)
        .param("to", dates.to)
        .with_setting("max_result_rows", max_rows.as_str())
        .with_setting("result_overflow_mode", "throw")
        .with_setting("max_rows_in_set", max_rows.as_str())
        .with_setting("set_overflow_mode", "throw")
        .with_setting("max_execution_time", limits.max_seconds.to_string())
}

fn triples(scopes: &[PortfolioScope]) -> Vec<(Uuid, Uuid, u64)> {
    scopes
        .iter()
        .map(|s| (s.project, s.environment, s.generation))
        .collect()
}

fn pairs(scopes: &[PortfolioScope]) -> Vec<(Uuid, Uuid)> {
    scopes.iter().map(|s| (s.project, s.environment)).collect()
}

/// Routing facts (markers and dirty cursors) of every project's days.
pub async fn load_portfolio_facts(
    client: &AnalyticsHttp,
    scopes: &[PortfolioScope],
    dates: PortfolioDates,
    limits: PortfolioLimits,
) -> Result<ByProject<DayFacts>, ReportReadError> {
    let markers = bounded(client.query(PORTFOLIO_DAY_MARKERS), dates, limits)
        .param("scopes", triples(scopes))
        .fetch_all::<MarkerRow>()
        .await?;
    let dirty = bounded(client.query(PORTFOLIO_DIRTY_CURSORS), dates, limits)
        .param("pairs", pairs(scopes))
        .fetch_all::<DirtyRow>()
        .await?;
    let mut facts: ByProject<DayFacts> = BTreeMap::new();
    for row in markers {
        let day = facts
            .entry(row.project_id)
            .or_default()
            .entry(row.analytic_date)
            .or_default();
        day.marker = Some(AggDayMarker {
            metrics_v: row.metrics_v,
            source: SourceCursor {
                epoch: row.source_epoch,
                txid: row.source_txid,
                seq: row.source_seq,
            },
            events: row.events,
        });
    }
    for row in dirty {
        let day = facts
            .entry(row.project_id)
            .or_default()
            .entry(row.analytic_date)
            .or_default();
        day.max_dirty = Some(SourceCursor {
            epoch: row.journal_epoch,
            txid: row.journal_txid,
            seq: row.journal_seq,
        });
    }
    Ok(facts)
}

/// The four portfolio counters of every project's aggregate days (the
/// other `DayTotals` fields stay 0: the portfolio shows none of them).
pub async fn load_portfolio_counters(
    client: &AnalyticsHttp,
    scopes: &[PortfolioScope],
    dates: PortfolioDates,
    limits: PortfolioLimits,
) -> Result<ByProject<DayTotals>, ReportReadError> {
    let rows = bounded(client.query(PORTFOLIO_AGG_DAY), dates, limits)
        .param("scopes", triples(scopes))
        .fetch_all::<CountersRow>()
        .await?;
    let mut out: ByProject<DayTotals> = BTreeMap::new();
    for row in rows {
        out.entry(row.project_id).or_default().insert(
            row.analytic_date,
            DayTotals {
                visitors: row.visitors,
                pageviews: row.pageviews,
                events: row.events,
                server_events: row.server_events,
                ..DayTotals::default()
            },
        );
    }
    Ok(out)
}

/// The primary-goal cells of every project that has one, per day.
pub async fn load_portfolio_goal_cells(
    client: &AnalyticsHttp,
    goals: &[PortfolioGoal],
    dates: PortfolioDates,
    limits: PortfolioLimits,
) -> Result<ByProject<Vec<GoalAggCell>>, ReportReadError> {
    let keys: Vec<(Uuid, Uuid, u64, &str, &str, &str)> = goals
        .iter()
        .map(|g| {
            let s = g.scope;
            let class = g.source_class;
            (
                s.project,
                s.environment,
                s.generation,
                g.dimension,
                class,
                g.value.as_str(),
            )
        })
        .collect();
    let rows = bounded(client.query(PORTFOLIO_GOAL_CELLS), dates, limits)
        .param("goals", keys)
        .fetch_all::<GoalCellRow>()
        .await?;
    let mut out: ByProject<Vec<GoalAggCell>> = BTreeMap::new();
    for row in rows {
        out.entry(row.project_id)
            .or_default()
            .entry(row.analytic_date)
            .or_default()
            .push(GoalAggCell {
                analytic_date: row.analytic_date,
                source_class: row.source_class,
                value: row.value,
                events: row.events,
                pageviews: row.pageviews,
                visitor_days: row.visitor_days,
                pageview_visitor_days: row.pageview_visitor_days,
            });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BATCHED: [&str; 4] = [
        PORTFOLIO_DAY_MARKERS,
        PORTFOLIO_DIRTY_CURSORS,
        PORTFOLIO_AGG_DAY,
        PORTFOLIO_GOAL_CELLS,
    ];

    /// The template without its `--` comment lines.
    fn code(sql: &str) -> String {
        sql.lines()
            .filter(|line| !line.trim_start().starts_with("--"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn batched_reads_carry_one_bounded_scope_list_and_dates() {
        for sql in BATCHED {
            assert_eq!(sql.matches(":Array(Tuple(UUID, UUID").count(), 1, "{sql}");
            assert!(sql.contains("{from:Date}") && sql.contains("{to:Date}"));
            assert!(sql.contains("project_id,\n"), "rows say whose they are");
            assert!(!sql.contains('?'));
        }
        assert!(!code(PORTFOLIO_DIRTY_CURSORS).contains("generation"));
        for sql in [
            PORTFOLIO_DAY_MARKERS,
            PORTFOLIO_AGG_DAY,
            PORTFOLIO_GOAL_CELLS,
        ] {
            assert!(sql.contains("(project_id, environment_id, generation"));
        }
    }

    #[test]
    fn the_counters_read_only_the_shown_columns() {
        let sql = code(PORTFOLIO_AGG_DAY);
        let select = sql.split("FROM").next().expect("select");
        for hidden in ["visits", "bounces", "duration_us", "visit_pageviews"] {
            assert!(!select.contains(hidden), "{hidden}");
        }
    }
}
