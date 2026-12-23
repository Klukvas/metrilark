//! Goals of a report: which goals it reads, and their dimension cells
//! (3-05 S3/S6). Shared by `getGoalsReport` and `getOverviewReport` with
//! `goal_id`, so both see the same goals from the same day sources.

use super::reject_to_api;
use crate::{dto, error::ApiError};
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_query::timeseries::DayBounds;
use metrilark_query::{
    DaySource, GoalDimCell, GoalSpec, Interval, Period, PeriodPlan, ReportDayEvents, ReportReject,
    ReportRequest, goal_dim_key, matching_day_source, report_tz_analytic_dates,
    report_tz_goal_cells,
};
use metrilark_storage::report_ch::GoalAggCell;
use metrilark_storage::report_ch::ReportEnvironment;
use metrilark_storage::{clickhouse::AnalyticsHttp, projects::GoalView};
use std::collections::{BTreeMap, BTreeSet};

/// A goal cell of `agg_dim_daily` or of a raw day as the query layer folds it.
pub(super) fn goal_dim_cell(cell: GoalAggCell) -> GoalDimCell {
    GoalDimCell {
        analytic_date: cell.analytic_date,
        source_class: cell.source_class.as_str().to_string(),
        value: cell.value,
        events: cell.events,
        pageviews: cell.pageviews,
        visitor_days: cell.visitor_days,
        pageview_visitor_days: cell.pageview_visitor_days,
    }
}

/// Report rows of the project's goals, in stored order. A goal whose stored
/// condition no report can read is left out and logged; the condition is
/// validated on write, so this only guards a hand-edited row.
pub(super) fn report_goal_specs(goals: &[GoalView]) -> Vec<(uuid::Uuid, GoalSpec)> {
    goals
        .iter()
        .filter_map(|goal| match goal_dim_key(&goal.match_) {
            Some(key) => Some((
                goal.id,
                GoalSpec {
                    goal_id: dto::typeid("goal", goal.id),
                    name: goal.name.clone(),
                    key,
                },
            )),
            None => {
                tracing::warn!(
                    target: "metrilark_api::reports",
                    code = "report_goal_condition_unreadable",
                    goal_id = %goal.id,
                    "report goal condition unreadable; goal skipped"
                );
                None
            }
        })
        .collect()
}

/// The goal named by `goal_id`: one of this project's report goals, else
/// 404 `not_found` (OpenAPI `NotFound`, as an unknown funnel is for
/// `getFunnelReport`). A goal `getGoalsReport` leaves out is not found here
/// either.
pub(super) async fn report_goal(
    repository: &metrilark_storage::projects::PgProjects,
    reader: metrilark_storage::projects::ReportReader<'_>,
    rule: &metrilark_control::authz::Rule,
    org: uuid::Uuid,
    project: uuid::Uuid,
    goal_id: uuid::Uuid,
) -> Result<GoalSpec, ApiError> {
    let goals = repository
        .list_goals(reader, rule, org, project)
        .await
        .map_err(ApiError::from)?;
    report_goal_specs(&goals)
        .into_iter()
        .find(|(id, _)| *id == goal_id)
        .map(|(_, spec)| spec)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))
}

/// Goal cells of one side. In the project timezone: per analytic day from
/// `agg_dim_daily` or raw by `force_raw` and the partial-day rule. In a
/// foreign timezone: raw events of the side's actual interval grouped by the
/// report's local date (`DaySourceRule::goal_cells`).
#[allow(clippy::too_many_arguments)]
pub(super) async fn load_goal_cells(
    client: &AnalyticsHttp,
    project: uuid::Uuid,
    env_id: ReportEnvironment,
    generation: u64,
    req: &ReportRequest,
    bounds: DayBounds<'_>,
    plan: &PeriodPlan,
    until: Option<DateTime<Utc>>,
    hidden: &BTreeSet<&str>,
    force_raw: bool,
    specs: &[GoalSpec],
) -> Result<Vec<GoalDimCell>, ApiError> {
    let dimensions: Vec<&str> = ["path", "name"]
        .into_iter()
        .filter(|dimension| specs.iter().any(|spec| spec.key.dimension == *dimension))
        .collect();
    if dimensions.is_empty() {
        return Ok(Vec::new());
    }
    if !req.matches_project_timezone {
        let interval = bounds
            .actual_interval(req.period, until, req.now)
            .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))?;
        let groups = report_tz_groups_in(
            client,
            project,
            env_id,
            generation,
            req.report_timezone,
            interval,
            req.period,
        )
        .await?;
        return Ok(dimensions
            .into_iter()
            .flat_map(|dimension| report_tz_goal_cells(&groups, dimension))
            .collect());
    }
    let mut out = Vec::new();
    for dimension in dimensions {
        out.extend(
            load_goal_dim_cells(
                client,
                project,
                env_id,
                generation,
                dimension,
                (req, bounds),
                plan,
                until,
                hidden,
                force_raw,
            )
            .await?,
        );
    }
    Ok(out)
}

/// Report-date goal groups of the raw events in `interval` (a side of
/// `period` in the report's timezone); also the goal series' daily points
/// in a foreign timezone (3-10 S3).
pub(super) async fn report_tz_groups_in(
    client: &AnalyticsHttp,
    project: uuid::Uuid,
    env_id: ReportEnvironment,
    generation: u64,
    report_timezone: &str,
    interval: Interval,
    period: Period,
) -> Result<Vec<ReportDayEvents>, ApiError> {
    if interval.end <= interval.start {
        return Ok(Vec::new());
    }
    let analytic = report_tz_analytic_dates(period);
    let groups = metrilark_storage::report_ch::load_report_tz_goal_groups(
        client,
        project,
        env_id,
        generation,
        report_timezone,
        interval.start,
        interval.end,
        analytic.from,
        analytic.to,
    )
    .await
    .map_err(|_| reject_to_api(ReportReject::unavailable()))?;
    Ok(groups
        .into_iter()
        .map(|group| ReportDayEvents {
            report_date: group.report_date,
            source_class: group.source_class,
            name: group.name,
            path: group.path,
            visitor_id: group.visitor_id,
            device_type: group.device_type,
            bill_class: group.bill_class,
            events: group.events,
        })
        .collect())
}

#[allow(clippy::too_many_arguments)]
async fn load_goal_dim_cells(
    client: &AnalyticsHttp,
    project: uuid::Uuid,
    env_id: ReportEnvironment,
    generation: u64,
    dimension: &str,
    (req, bounds): (&ReportRequest, DayBounds<'_>),
    plan: &PeriodPlan,
    until: Option<DateTime<Utc>>,
    hidden: &BTreeSet<&str>,
    force_raw: bool,
) -> Result<Vec<GoalDimCell>, ApiError> {
    let from = plan.days.first().map(|d| d.date).unwrap_or(req.period.from);
    let to = plan.days.last().map(|d| d.date).unwrap_or(req.period.to);

    let mut agg_by_day: BTreeMap<NaiveDate, Vec<GoalDimCell>> = BTreeMap::new();
    // Skip agg load when every aggregate day remaps to raw (force_raw or all partial).
    let need_agg = plan.days.iter().any(|d| {
        let cut = bounds.day_cut(d.date, until, req.now);
        matches!(
            matching_day_source(d.source, cut.partial, force_raw, true),
            DaySource::Aggregates { .. }
        )
    });
    if need_agg {
        let cells = metrilark_storage::report_ch::load_agg_dim_goals(
            client, project, env_id.id, generation, from, to, dimension,
        )
        .await
        .map_err(|_| reject_to_api(ReportReject::unavailable()))?;
        for cell in cells {
            agg_by_day
                .entry(cell.analytic_date)
                .or_default()
                .push(goal_dim_cell(cell));
        }
    }

    let mut out = Vec::new();
    for day in &plan.days {
        let day_cut = bounds.day_cut(day.date, until, req.now);
        // Same rule as visitors denominator in load_side_totals(force_raw, partial_agg_raw=true).
        let source = matching_day_source(day.source, day_cut.partial, force_raw, true);

        match source {
            DaySource::Empty => {}
            DaySource::Aggregates { .. } => {
                if let Some(cells) = agg_by_day.get(&day.date) {
                    out.extend(cells.iter().cloned());
                }
            }
            DaySource::Raw => {
                let cells = metrilark_storage::report_ch::load_raw_day_goal_cells(
                    client,
                    project,
                    env_id,
                    generation,
                    day.date,
                    dimension,
                    hidden,
                    day_cut.cut,
                )
                .await
                .map_err(|_| reject_to_api(ReportReject::unavailable()))?;
                out.extend(cells.into_iter().map(goal_dim_cell));
            }
        }
    }
    Ok(out)
}
