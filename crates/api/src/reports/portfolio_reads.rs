//! The reads of `getPortfolioReport` (3-10 S7): the watermark, then every
//! project's day facts, gaps, counters and goal cells in one read each, and
//! the raw days counted in ClickHouse in bounded chunks under one budget
//! (review M1, decision S7-11).

use super::portfolio::{PortfolioCall, PortfolioProject, internal, over_budget, read_failed};
use super::to_query_facts;
use crate::{dto, error::ApiError};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use metrilark_metrics::DayTotals;
use metrilark_query::portfolio::{
    DayFold, GoalValueCounts, MergedGap, PortfolioRequest, PortfolioRow, ProjectPlan,
    day_fold_of_counts, plan_project, project_numbers, read_window,
};
use metrilark_query::timeseries::ProjectDays;
use metrilark_query::{DaySource, GapReason, merge_gaps};
use metrilark_storage::clickhouse::AnalyticsHttp;
use metrilark_storage::projects::DataGapRow;
use metrilark_storage::report_ch::{GoalAggCell, RawTable};
use metrilark_storage::report_ch_portfolio::{
    ByProject, PortfolioDates, PortfolioGoal, PortfolioLimits, PortfolioScope,
    load_portfolio_counters, load_portfolio_facts, load_portfolio_goal_cells,
};
use metrilark_storage::report_ch_portfolio_raw::{
    PortfolioRawDay, PortfolioRawError, RawDayCounts, RawGoalKey, load_portfolio_raw,
};
use metrilark_storage::report_ch_realtime::load_watermark;
use std::collections::BTreeMap;
use uuid::Uuid;

/// The watermark and the rows of the projects, control-plane order.
pub(super) struct PortfolioReads {
    pub watermark: Option<DateTime<Utc>>,
    pub rows: Vec<PortfolioRow>,
}

/// What every read of one call shares.
struct ReadScope<'a> {
    org: Uuid,
    client: &'a AnalyticsHttp,
    dates: PortfolioDates,
    limits: PortfolioLimits,
}

/// Gap rows as typed, merged gaps per environment; a reason this build
/// cannot read fails the report (dropping it would show the gap's data).
fn merged_gaps(
    org: Uuid,
    rows: BTreeMap<Uuid, Vec<DataGapRow>>,
) -> Result<BTreeMap<Uuid, Vec<MergedGap>>, ApiError> {
    rows.into_iter()
        .map(|(environment, gaps)| {
            let typed = gaps
                .into_iter()
                .map(|row| match GapReason::parse(&row.reason) {
                    Some(reason) => Ok((row.from_ts, row.to_ts, reason)),
                    None => Err(internal(org, "unknown_gap_reason", "data_gaps.reason")),
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok((environment, merge_gaps(typed)))
        })
        .collect()
}

/// The gaps that can touch any project's report: from a day before the
/// window's first date (no zone is a day ahead of UTC) to `now`.
///
/// Review m5: this is a second control-plane read transaction after
/// `portfolio_context`, so the project list and the gaps may come from two
/// snapshots. Gaps only ever widen what is null, and a project deleted in
/// between merely gets the gaps of an environment it no longer reports;
/// a gap recorded in between is shown, as it would be one request later.
async fn load_gaps(
    call: &PortfolioCall<'_>,
    projects: &[PortfolioProject],
    from: NaiveDate,
    now: DateTime<Utc>,
) -> Result<BTreeMap<Uuid, Vec<MergedGap>>, ApiError> {
    let environments: Vec<Uuid> = projects.iter().map(|p| p.row.environment).collect();
    let start = from.and_time(chrono::NaiveTime::MIN).and_utc() - Duration::days(1);
    let rows = call
        .repository
        .portfolio_gaps(
            &call.session.digest,
            call.rule,
            call.org,
            &environments,
            start,
            now,
        )
        .await
        .map_err(ApiError::from)?;
    merged_gaps(call.org, rows)
}

fn reads_aggregates(plan: &ProjectPlan) -> bool {
    plan.reads()
        .any(|day| matches!(day.source, DaySource::Aggregates { .. }))
}

/// The counters and goal cells of every project that reads aggregates.
async fn load_aggregates(
    read: &ReadScope<'_>,
    projects: &[PortfolioProject],
    plans: &[ProjectPlan],
) -> Result<(ByProject<DayTotals>, ByProject<Vec<GoalAggCell>>), ApiError> {
    let indexes: Vec<usize> = (0..projects.len())
        .filter(|i| reads_aggregates(&plans[*i]))
        .collect();
    if indexes.is_empty() {
        return Ok((BTreeMap::new(), BTreeMap::new()));
    }
    let scopes: Vec<PortfolioScope> = indexes.iter().map(|i| projects[*i].scope).collect();
    let counters = load_portfolio_counters(read.client, &scopes, read.dates, read.limits)
        .await
        .map_err(|e| read_failed(read.org, "counters", &e))?;
    let goals: Vec<PortfolioGoal> = indexes
        .iter()
        .filter_map(|i| {
            let project = &projects[*i];
            project.goal.as_ref().map(|goal| PortfolioGoal {
                scope: project.scope,
                dimension: goal.key.dimension,
                source_class: goal.key.source_class,
                value: goal.key.value.clone(),
            })
        })
        .collect();
    if goals.is_empty() {
        return Ok((counters, BTreeMap::new()));
    }
    let cells = load_portfolio_goal_cells(read.client, &goals, read.dates, read.limits)
        .await
        .map_err(|e| read_failed(read.org, "goal_cells", &e))?;
    Ok((counters, cells))
}

/// Raw days of every project with each day's cut (`until`, `now` for
/// today, `now` for a whole dirty day) and the project's goal key.
fn raw_days(
    projects: &[PortfolioProject],
    plans: &[ProjectPlan],
    now: DateTime<Utc>,
) -> Vec<PortfolioRawDay> {
    projects
        .iter()
        .zip(plans)
        .flat_map(|(project, plan)| {
            let goal = project.goal.as_ref().map(|goal| RawGoalKey {
                dimension: goal.key.dimension,
                value: goal.key.value.clone(),
            });
            plan.reads()
                .filter(|day| day.source == DaySource::Raw)
                .map(|day| PortfolioRawDay {
                    scope: project.scope,
                    date: day.date,
                    cut: day.cut.unwrap_or(now),
                    goal: goal.clone(),
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Folds of one project's raw days from the counts ClickHouse made: equal
/// to F over the same rows for what the portfolio shows (decision S7-11).
fn raw_folds(
    project: &PortfolioProject,
    plan: &ProjectPlan,
    counts: Option<&BTreeMap<NaiveDate, RawDayCounts>>,
) -> BTreeMap<NaiveDate, DayFold> {
    plan.reads()
        .filter(|day| day.source == DaySource::Raw)
        .map(|day| {
            let day_counts = counts
                .and_then(|c| c.get(&day.date))
                .copied()
                .unwrap_or_default();
            let goal = project.goal.as_ref().zip(day_counts.goal).map(|(spec, g)| {
                let counts = GoalValueCounts {
                    value_events: g.value_events,
                    ranked_before: g.ranked_before,
                    browser_pageviews: g.browser_pageviews,
                    browser_events: g.browser_events,
                    server_events: g.server_events,
                    visitor_days: g.visitor_days,
                    pageview_visitor_days: g.pageview_visitor_days,
                };
                (spec, counts)
            });
            let fold = day_fold_of_counts(day.date, day_counts.totals, goal);
            (day.date, fold)
        })
        .collect()
}

/// The raw counts of every project's raw days under the portfolio's raw
/// budget; a failed read or a spent budget refuses the whole portfolio.
async fn load_raw(
    read: &ReadScope<'_>,
    table: RawTable,
    days: &[PortfolioRawDay],
) -> Result<ByProject<RawDayCounts>, ApiError> {
    load_portfolio_raw(read.client, table, days, read.limits)
        .await
        .map_err(|error| match error {
            PortfolioRawError::Read { read: name, error } => read_failed(read.org, name, &error),
            PortfolioRawError::OverBudget { reason } => over_budget(read.org, reason, days.len()),
        })
}

/// Folds of one project's aggregate days from the batched reads.
fn aggregate_folds(
    plan: &ProjectPlan,
    counters: Option<&BTreeMap<NaiveDate, DayTotals>>,
    cells: Option<&BTreeMap<NaiveDate, Vec<GoalAggCell>>>,
) -> BTreeMap<NaiveDate, DayFold> {
    plan.reads()
        .filter(|day| matches!(day.source, DaySource::Aggregates { .. }))
        .map(|day| {
            let totals = counters.and_then(|c| c.get(&day.date)).copied();
            let goal_cells = cells
                .and_then(|c| c.get(&day.date))
                .map(|c| {
                    c.iter()
                        .cloned()
                        .map(super::goal_cells::goal_dim_cell)
                        .collect()
                })
                .unwrap_or_default();
            let fold = DayFold {
                totals: totals.unwrap_or_default(),
                goal_cells,
            };
            (day.date, fold)
        })
        .collect()
}

fn portfolio_row(
    project: &PortfolioProject,
    plan: ProjectPlan,
    folds: &BTreeMap<NaiveDate, DayFold>,
    req: &PortfolioRequest,
) -> PortfolioRow {
    let row = &project.row;
    PortfolioRow {
        project_id: dto::typeid("prj", row.id),
        name: row.name.clone(),
        domain: row.domain.clone(),
        timezone: project.timezone,
        zone: project.zone,
        history: project.history.clone(),
        last_accepted_at: row.last_accepted_at,
        primary_goal_id: row
            .primary_goal
            .as_ref()
            .map(|(id, _)| dto::typeid("goal", *id)),
        numbers: project_numbers(&plan, req.compare, folds, project.goal.clone()),
        plan,
    }
}

/// Every read of the portfolio; one failure fails the whole report.
pub(super) async fn read_portfolio(
    call: &PortfolioCall<'_>,
    client: &AnalyticsHttp,
    table: RawTable,
    req: &PortfolioRequest,
    projects: &[PortfolioProject],
) -> Result<PortfolioReads, ApiError> {
    let org = call.org;
    let watermark = load_watermark(client, &call.app.checkpoint_stream)
        .await
        .map_err(|e| read_failed(org, "watermark", &e))?;
    if projects.is_empty() {
        return Ok(PortfolioReads {
            watermark,
            rows: Vec::new(),
        });
    }
    let (from, to) = read_window(req);
    let read = ReadScope {
        org,
        client,
        dates: PortfolioDates { from, to },
        limits: PortfolioLimits::DEFAULT,
    };
    let scopes: Vec<PortfolioScope> = projects.iter().map(|p| p.scope).collect();
    let mut facts = load_portfolio_facts(client, &scopes, read.dates, read.limits)
        .await
        .map_err(|e| read_failed(org, "facts", &e))?;
    let gaps = load_gaps(call, projects, from, req.now).await?;
    let plans: Vec<ProjectPlan> = projects
        .iter()
        .map(|p| {
            let days = to_query_facts(facts.remove(&p.row.id).unwrap_or_default());
            let merged = gaps.get(&p.row.environment).map_or(&[][..], Vec::as_slice);
            let floor = p
                .row
                .timezone_floor_date
                .zip(p.row.timezone_floor_day_start);
            plan_project(
                req,
                &p.frame,
                ProjectDays::new(&p.history, floor),
                &days,
                merged,
            )
        })
        .collect();
    let (counters, cells) = load_aggregates(&read, projects, &plans).await?;
    let raw = load_raw(&read, table, &raw_days(projects, &plans, req.now)).await?;
    let rows = projects
        .iter()
        .zip(plans)
        .map(|(project, plan)| {
            let id = project.row.id;
            let mut folds = aggregate_folds(&plan, counters.get(&id), cells.get(&id));
            folds.extend(raw_folds(project, &plan, raw.get(&id)));
            portfolio_row(project, plan, &folds, req)
        })
        .collect();
    Ok(PortfolioReads { watermark, rows })
}
