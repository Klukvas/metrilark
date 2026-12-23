//! The raw days of `getPortfolioReport` counted in ClickHouse (3-10 S7,
//! review M1, decision S7-11): today, the paired «today» before `until`
//! and dirty days of every project. The portfolio shows four counters and
//! one goal cell per project, and both are sums ClickHouse can make exactly
//! as F does (`portfolio_raw_totals.ch.sql`, `portfolio_raw_goal.ch.sql`),
//! so no event leaves ClickHouse: a chunk answers one small row per day.
//!
//! Every read keeps the caps of [`PortfolioLimits`]; all reads of one
//! portfolio share its raw budget — rows counted and wall-clock time.
//! Past either the reads stop with [`PortfolioRawError::OverBudget`]:
//! the whole portfolio is refused, never answered without some days.

use crate::clickhouse::AnalyticsHttp;
use crate::report_ch::RawTable;
use crate::report_ch_error::{ReportReadError, TIMEOUT_EXCEEDED, TOO_MANY_ROWS};
use crate::report_ch_portfolio::{
    ByProject, MAX_PORTFOLIO_PROJECTS, PortfolioDates, PortfolioLimits, PortfolioScope, bounded,
};
use chrono::{DateTime, NaiveDate, Utc};
use clickhouse::Row;
use metrilark_metrics::DayTotals;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const PORTFOLIO_RAW_TOTALS: &str =
    include_str!("../../query/src/sql/portfolio_raw_totals.ch.sql");
pub const PORTFOLIO_RAW_TOTALS_STAGING: &str =
    include_str!("../../query/src/sql/portfolio_raw_totals_staging.ch.sql");
pub const PORTFOLIO_RAW_GOAL: &str = include_str!("../../query/src/sql/portfolio_raw_goal.ch.sql");
pub const PORTFOLIO_RAW_GOAL_STAGING: &str =
    include_str!("../../query/src/sql/portfolio_raw_goal_staging.ch.sql");

/// Raw days one read carries at most: two per project (today and the
/// paired «today») fit in one read; dirty days add reads, never a longer
/// parameter.
pub const RAW_DAYS_PER_READ: usize = 2 * MAX_PORTFOLIO_PROJECTS;

/// The enum values and the dimension name the templates compare with:
/// parameters, never literals in the query text.
const BOT_DEVICE: &str = "bot";
const DIAGNOSTIC_BILL: &str = "diagnostic";
const PUBLIC_BROWSER: &str = "public_browser";
const TRUSTED_SERVER: &str = "trusted_server";
const PAGEVIEW: &str = "pageview";
const PATH_DIMENSION: &str = "path";

/// The primary goal's dimension (`path` or `name`) and value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawGoalKey {
    pub dimension: &'static str,
    pub value: String,
}

/// One raw day a project reads: rows accepted before `cut`, and its goal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortfolioRawDay {
    pub scope: PortfolioScope,
    pub date: NaiveDate,
    pub cut: DateTime<Utc>,
    pub goal: Option<RawGoalKey>,
}

/// The goal value of one raw day as `portfolio_raw_goal.ch.sql` counts it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct RawGoalCounts {
    pub value_events: u64,
    pub ranked_before: u64,
    pub browser_pageviews: u64,
    pub browser_events: u64,
    pub server_events: u64,
    pub visitor_days: u64,
    pub pageview_visitor_days: u64,
}

/// One raw day's counters, and its goal value's counts when it has a goal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RawDayCounts {
    pub totals: DayTotals,
    pub goal: Option<RawGoalCounts>,
}

/// Why the raw days of a portfolio were not counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortfolioRawError {
    /// A read failed or over-ran its caps; `read` names it.
    Read {
        read: &'static str,
        error: ReportReadError,
    },
    /// The portfolio's raw budget ran out; `reason` is snake_case.
    OverBudget { reason: &'static str },
}

#[derive(Debug, Clone, Deserialize, Row)]
struct TotalsRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
    raw_rows: u64,
    visitors: u64,
    pageviews: u64,
    events: u64,
    server_events: u64,
}

#[derive(Debug, Clone, Deserialize, Row)]
struct GoalRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
    value_events: u64,
    ranked_before: u64,
    browser_pageviews: u64,
    browser_events: u64,
    server_events: u64,
    visitor_days: u64,
    pageview_visitor_days: u64,
}

const OVER_ROWS: PortfolioRawError = PortfolioRawError::OverBudget {
    reason: "raw_rows_over_budget",
};
const OVER_DEADLINE: PortfolioRawError = PortfolioRawError::OverBudget {
    reason: "raw_deadline_exceeded",
};

/// One read's share of the budget. `deadline_bound`: its seconds are what
/// is left of the budget, so its timeout is the budget's deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReadAllowance {
    seconds: u64,
    rows: u64,
    deadline_bound: bool,
}

/// What the raw reads of one portfolio have spent.
struct RawBudget {
    limits: PortfolioLimits,
    started: Instant,
    rows: u64,
}

impl RawBudget {
    fn new(limits: PortfolioLimits) -> Self {
        Self {
            limits,
            started: Instant::now(),
            rows: 0,
        }
    }

    /// What the next read may spend: whole seconds left of the budget (at
    /// most one read's cap) and the raw rows left, so ClickHouse itself
    /// stops a read that would overspend; nothing left — the reads stop.
    fn next_read(&self) -> Result<ReadAllowance, PortfolioRawError> {
        let total = Duration::from_secs(self.limits.max_raw_seconds);
        let left = total.saturating_sub(self.started.elapsed());
        if left.is_zero() {
            return Err(OVER_DEADLINE);
        }
        let rows = self.limits.max_raw_rows.saturating_sub(self.rows);
        if rows == 0 {
            return Err(OVER_ROWS);
        }
        let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
        Ok(ReadAllowance {
            seconds: seconds.min(self.limits.max_seconds),
            rows,
            deadline_bound: seconds <= self.limits.max_seconds,
        })
    }

    fn count(&mut self, rows: u64) -> Result<(), PortfolioRawError> {
        self.rows = self.rows.saturating_add(rows);
        if self.rows > self.limits.max_raw_rows {
            return Err(OVER_ROWS);
        }
        Ok(())
    }
}

fn instant(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

/// The chunk's keys, cuts and date range, with the shared parameters.
fn chunk_query(
    query: clickhouse::query::Query,
    days: &[PortfolioRawDay],
    limits: PortfolioLimits,
    allowance: ReadAllowance,
) -> clickhouse::query::Query {
    let dates = PortfolioDates {
        from: days.iter().map(|d| d.date).min().unwrap_or_default(),
        to: days.iter().map(|d| d.date).max().unwrap_or_default(),
    };
    let keys: Vec<(Uuid, Uuid, u64, NaiveDate)> = days
        .iter()
        .map(|d| {
            (
                d.scope.project,
                d.scope.environment,
                d.scope.generation,
                d.date,
            )
        })
        .collect();
    let cuts: Vec<String> = days.iter().map(|d| instant(d.cut)).collect();
    // No read may scan more raw rows than the budget has left.
    let max_scan = allowance.rows.to_string();
    bounded(query, dates, limits)
        .with_setting("max_rows_to_read", max_scan.as_str())
        .with_setting("read_overflow_mode", "throw")
        .param("keys", keys)
        .param("cuts", cuts)
        .param("utc", "UTC")
        .param("bot", BOT_DEVICE)
        .param("diagnostic", DIAGNOSTIC_BILL)
        .param("browser", PUBLIC_BROWSER)
        .param("server", TRUSTED_SERVER)
        .param("pageview", PAGEVIEW)
        .with_setting("max_execution_time", allowance.seconds.to_string())
}

fn totals_query(table: RawTable, client: &AnalyticsHttp) -> clickhouse::query::Query {
    // `.query(` takes the template constant itself (ch-templates lint).
    match table {
        RawTable::Production => client.query(PORTFOLIO_RAW_TOTALS),
        RawTable::Staging => client.query(PORTFOLIO_RAW_TOTALS_STAGING),
    }
}

fn goal_query(table: RawTable, client: &AnalyticsHttp) -> clickhouse::query::Query {
    match table {
        RawTable::Production => client.query(PORTFOLIO_RAW_GOAL),
        RawTable::Staging => client.query(PORTFOLIO_RAW_GOAL_STAGING),
    }
}

/// A read ClickHouse stopped at the budget's own limits is over the
/// budget, not a failed read: the rows left (`max_rows_to_read`), or the
/// time left when that was the read's timeout.
fn read_error(
    read: &'static str,
    allowance: ReadAllowance,
) -> impl Fn(clickhouse::error::Error) -> PortfolioRawError {
    move |error| {
        let error = ReportReadError::from(error);
        match error.cause.as_str() {
            TOO_MANY_ROWS => OVER_ROWS,
            TIMEOUT_EXCEEDED if allowance.deadline_bound => OVER_DEADLINE,
            _ => PortfolioRawError::Read { read, error },
        }
    }
}

async fn count_totals(
    client: &AnalyticsHttp,
    table: RawTable,
    chunk: &[PortfolioRawDay],
    budget: &mut RawBudget,
    out: &mut ByProject<RawDayCounts>,
) -> Result<(), PortfolioRawError> {
    let allowance = budget.next_read()?;
    let rows = chunk_query(totals_query(table, client), chunk, budget.limits, allowance)
        .fetch_all::<TotalsRow>()
        .await
        .map_err(read_error("raw_totals", allowance))?;
    for row in rows {
        budget.count(row.raw_rows)?;
        let day = out
            .entry(row.project_id)
            .or_default()
            .entry(row.analytic_date)
            .or_default();
        day.totals = DayTotals {
            visitors: row.visitors,
            pageviews: row.pageviews,
            events: row.events,
            server_events: row.server_events,
            ..DayTotals::default()
        };
    }
    Ok(())
}

async fn count_goals(
    client: &AnalyticsHttp,
    table: RawTable,
    chunk: &[PortfolioRawDay],
    budget: &mut RawBudget,
    out: &mut ByProject<RawDayCounts>,
) -> Result<(), PortfolioRawError> {
    let allowance = budget.next_read()?;
    let goals: Vec<&RawGoalKey> = chunk.iter().filter_map(|d| d.goal.as_ref()).collect();
    let dimensions: Vec<&str> = goals.iter().map(|g| g.dimension).collect();
    let values: Vec<&str> = goals.iter().map(|g| g.value.as_str()).collect();
    let max_groups = budget.limits.max_rows.to_string();
    let rows = chunk_query(goal_query(table, client), chunk, budget.limits, allowance)
        .param("dimensions", dimensions)
        .param("goal_values", values)
        .param("path_dimension", PATH_DIMENSION)
        .with_setting("max_rows_to_group_by", max_groups.as_str())
        .with_setting("group_by_overflow_mode", "throw")
        .fetch_all::<GoalRow>()
        .await
        .map_err(read_error("raw_goal", allowance))?;
    for row in rows {
        out.entry(row.project_id)
            .or_default()
            .entry(row.analytic_date)
            .or_default()
            .goal = Some(RawGoalCounts {
            value_events: row.value_events,
            ranked_before: row.ranked_before,
            browser_pageviews: row.browser_pageviews,
            browser_events: row.browser_events,
            server_events: row.server_events,
            visitor_days: row.visitor_days,
            pageview_visitor_days: row.pageview_visitor_days,
        });
    }
    Ok(())
}

/// The raw days counted per project and analytic date, in reads of at most
/// [`RAW_DAYS_PER_READ`] days under one budget. A day with no row has no
/// entry: zeros. A day with a goal and no row of its value has no goal
/// counts: no cell.
pub async fn load_portfolio_raw(
    client: &AnalyticsHttp,
    table: RawTable,
    days: &[PortfolioRawDay],
    limits: PortfolioLimits,
) -> Result<ByProject<RawDayCounts>, PortfolioRawError> {
    let mut budget = RawBudget::new(limits);
    let mut out: ByProject<RawDayCounts> = BTreeMap::new();
    for chunk in days.chunks(RAW_DAYS_PER_READ) {
        count_totals(client, table, chunk, &mut budget, &mut out).await?;
    }
    let with_goal: Vec<PortfolioRawDay> =
        days.iter().filter(|d| d.goal.is_some()).cloned().collect();
    for chunk in with_goal.chunks(RAW_DAYS_PER_READ) {
        count_goals(client, table, chunk, &mut budget, &mut out).await?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEMPLATES: [(&str, &str); 2] = [
        (PORTFOLIO_RAW_TOTALS, PORTFOLIO_RAW_TOTALS_STAGING),
        (PORTFOLIO_RAW_GOAL, PORTFOLIO_RAW_GOAL_STAGING),
    ];

    #[test]
    fn each_staging_twin_differs_only_in_the_table() {
        for (production, staging) in TEMPLATES {
            assert!(!production.contains("events_raw_staging"));
            assert_eq!(
                production.replace("FROM events_raw FINAL", "FROM events_raw_staging FINAL"),
                staging
            );
        }
    }

    /// No event leaves ClickHouse: the reads answer sums per project-day,
    /// keyed by the bounded chunk, cut per day, metric events only.
    #[test]
    fn the_raw_reads_aggregate_per_day_from_bounded_keys() {
        for (sql, _) in TEMPLATES {
            assert!(sql.contains("IN {keys:Array(Tuple(UUID, UUID, UInt64, Date))}"));
            assert!(sql.contains("{cuts:Array(String)}["));
            assert!(
                sql.contains("device_type != {bot:String} AND bill_class != {diagnostic:String}")
            );
            assert!(sql.contains("do_not_merge_across_partitions_select_final = 1"));
            assert!(!sql.contains("properties"));
            assert!(!sql.contains('?'));
        }
        assert!(PORTFOLIO_RAW_TOTALS.contains("GROUP BY project_id, analytic_date"));
        assert!(PORTFOLIO_RAW_GOAL.contains("GROUP BY slot\n"));
    }

    #[test]
    fn the_budget_stops_on_rows_and_on_time() {
        let limits = PortfolioLimits {
            max_raw_rows: 10,
            max_raw_seconds: 5,
            ..PortfolioLimits::DEFAULT
        };
        let mut budget = RawBudget::new(limits);
        assert_eq!(budget.next_read().map(|a| a.seconds), Ok(5));
        assert_eq!(budget.count(10), Ok(()));
        assert_eq!(
            budget.count(1),
            Err(PortfolioRawError::OverBudget {
                reason: "raw_rows_over_budget"
            })
        );
        let spent = RawBudget {
            started: Instant::now() - Duration::from_secs(6),
            ..RawBudget::new(limits)
        };
        assert_eq!(
            spent.next_read(),
            Err(PortfolioRawError::OverBudget {
                reason: "raw_deadline_exceeded"
            })
        );
        let late = RawBudget {
            started: Instant::now() - Duration::from_millis(3_500),
            ..RawBudget::new(limits)
        };
        assert_eq!(
            late.next_read().map(|a| a.seconds),
            Ok(2),
            "what is left, rounded up"
        );
    }

    #[test]
    fn a_read_spends_only_what_is_left_and_its_limits_are_the_budget() {
        let limits = PortfolioLimits {
            max_raw_rows: 10,
            max_raw_seconds: 5,
            max_seconds: 2,
            ..PortfolioLimits::DEFAULT
        };
        let mut budget = RawBudget::new(limits);
        assert_eq!(budget.count(7), Ok(()));
        let allowance = budget.next_read().expect("budget left");
        assert_eq!((allowance.rows, allowance.seconds), (3, 2));
        assert!(!allowance.deadline_bound, "the read's own cap is shorter");
        assert_eq!(budget.count(3), Ok(()));
        assert_eq!(budget.next_read(), Err(OVER_ROWS));
        let server = |code: u32, name: &str| {
            clickhouse::error::Error::BadResponse(format!(
                "Code: {code}. DB::Exception: x. ({name})"
            ))
        };
        let bound = ReadAllowance {
            seconds: 1,
            rows: 1,
            deadline_bound: true,
        };
        let map = |allowance, error| read_error("raw_totals", allowance)(error);
        assert_eq!(map(bound, server(158, "TOO_MANY_ROWS")), OVER_ROWS);
        assert_eq!(map(bound, server(159, "TIMEOUT_EXCEEDED")), OVER_DEADLINE);
        let own_cap = ReadAllowance {
            deadline_bound: false,
            ..bound
        };
        assert_eq!(
            map(own_cap, server(159, "TIMEOUT_EXCEEDED")),
            PortfolioRawError::Read {
                read: "raw_totals",
                error: ReportReadError {
                    cause: TIMEOUT_EXCEEDED.to_owned()
                }
            }
        );
    }
}
