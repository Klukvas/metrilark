//! `getBreakdownReport` with `goal_id` (3-10 S4, consilium 3-10 Q3).
//!
//! Every day is read raw (no «dimension × goal» aggregate, ADR-0006 §7): the
//! handler has already refused `raw_not_retained` before `raw_floor_date`
//! and admitted the request as `report_class` raw. Here: the comparison's
//! `errors[]` block, the raw budget over both sides before the first raw
//! read, then F per day and the assembly off the async workers. In a foreign
//! timezone the sides are read by report dates, like the overview's goal
//! cells. A filter narrows each side's population (3-10 S9).

use super::overview_frame::OverviewFrame;
use super::{base_envelope, reject_to_api};
use crate::error::ApiError;
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_query::breakdown_goal::{
    BreakdownGoalDay, BreakdownGoalQuery as RowsQuery, Floors, GoalBreakdownForm, GoalPrevious,
    GoalSideDays, breakdown_with_goal, fold_filtered_breakdown_goal_day, goal_side_reads,
    plan_goal_previous,
};
use metrilark_query::timeseries::DayBounds;
use metrilark_query::{
    CompareMode, DayFacts, DaySource, GoalSpec, Period, PeriodPlan, PreviousPeriod, ReportFilter,
    ReportReject, ReportRequest, comparison_echo, interval_unavailable,
};
use metrilark_storage::clickhouse::AnalyticsHttp;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Where the breakdown reads: the project's environment and generation.
pub(super) struct BreakdownScope<'a> {
    pub client: &'a AnalyticsHttp,
    pub project: uuid::Uuid,
    pub environment: metrilark_storage::report_ch::ReportEnvironment,
    pub generation: u64,
    pub checkpoint_stream: &'a str,
    pub hidden: &'a BTreeSet<&'a str>,
}

/// The validated request and what the handler already derived from it.
pub(super) struct BreakdownGoalQuery<'a> {
    pub dimension: &'a str,
    pub limit: u32,
    pub search: Option<&'a str>,
    pub filter: &'a ReportFilter,
    pub goal: &'a GoalSpec,
    pub req: &'a ReportRequest,
    pub bounds: DayBounds<'a>,
    pub plan: &'a PeriodPlan,
    pub facts: &'a BTreeMap<NaiveDate, DayFacts>,
    pub agg_floor: Option<NaiveDate>,
    pub raw_floor: Option<NaiveDate>,
    pub previous: Option<&'a PreviousPeriod>,
    pub unavailable: bool,
    pub prev_unavailable: bool,
}

fn unavailable() -> ApiError {
    reject_to_api(ReportReject::unavailable())
}

/// A broken F invariant (visits that do not cover the day's events) or a
/// lost blocking task: the report is refused rather than answered short.
fn internal(scope: &BreakdownScope<'_>, day: Option<NaiveDate>, reason: &str) -> ApiError {
    tracing::error!(
        target: "metrilark_api::reports",
        code = "breakdown_goal_fold_failed",
        project_id = %scope.project,
        environment_id = %scope.environment.id,
        analytic_date = ?day,
        reason,
        "breakdown goal day fold failed; report refused"
    );
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
}

/// The previous side's day facts (`agg_day` markers); none when it is not
/// compared or lies before the project's first day.
async fn previous_facts(
    scope: &BreakdownScope<'_>,
    query: &BreakdownGoalQuery<'_>,
) -> Result<BTreeMap<NaiveDate, DayFacts>, ApiError> {
    let Some(p) = query
        .previous
        .filter(|p| query.req.compare == CompareMode::PreviousPeriod && !p.incomplete_baseline)
    else {
        return Ok(BTreeMap::new());
    };
    let (facts, _) = metrilark_storage::report_ch::load_day_facts(
        scope.client,
        scope.project,
        scope.environment.id,
        scope.generation,
        p.period.from,
        p.period.to,
        scope.checkpoint_stream,
    )
    .await
    .map_err(|_| unavailable())?;
    Ok(super::to_query_facts(facts))
}

/// F of every raw day one side reads (`goal_side_reads`). In the project
/// timezone a day the plan has no data for is not read.
async fn read_side(
    scope: &BreakdownScope<'_>,
    query: &BreakdownGoalQuery<'_>,
    period: Period,
    plan: &PeriodPlan,
    until: Option<DateTime<Utc>>,
    in_gap: bool,
) -> Result<GoalSideDays, ApiError> {
    if in_gap {
        return Ok(GoalSideDays {
            days: Vec::new(),
            unavailable: true,
        });
    }
    let empty: BTreeSet<NaiveDate> = plan
        .days
        .iter()
        .filter(|day| matches!(day.source, DaySource::Empty))
        .map(|day| day.date)
        .collect();
    let mut days: Vec<BreakdownGoalDay> = Vec::new();
    for (date, window) in goal_side_reads(query.req, query.bounds, period, until) {
        if query.req.matches_project_timezone && empty.contains(&date) {
            continue;
        }
        let events = metrilark_storage::report_ch::load_raw_events(
            scope.client,
            scope.project,
            scope.environment,
            scope.generation,
            date,
            scope.hidden,
            None,
        )
        .await
        .map_err(|_| unavailable())?;
        if events.is_empty() {
            continue;
        }
        let dimension = query.dimension.to_owned();
        let goal = query.goal.key.clone();
        let filter = query.filter.clone();
        let built = tokio::task::spawn_blocking(move || {
            fold_filtered_breakdown_goal_day(events, &dimension, window, &goal, &filter)
        })
        .await
        .map_err(|_| internal(scope, Some(date), "blocking task lost"))?
        .map_err(|_| internal(scope, Some(date), "visits do not cover the events"))?;
        days.push(built);
    }
    Ok(GoalSideDays {
        days,
        unavailable: false,
    })
}

/// `data` and `errors[]` of a breakdown with a goal.
pub(super) async fn breakdown_goal_data(
    scope: &BreakdownScope<'_>,
    query: &BreakdownGoalQuery<'_>,
) -> Result<(Value, Option<Value>), ApiError> {
    let previous_facts = previous_facts(scope, query).await?;
    let previous = plan_goal_previous(
        query.req,
        (query.plan, query.facts),
        query.previous.cloned().map(|p| (p, &previous_facts)),
        Floors {
            agg: query.agg_floor,
            raw: query.raw_floor,
        },
    )
    .map_err(reject_to_api)?;

    let current = read_side(
        scope,
        query,
        query.req.period,
        query.plan,
        None,
        query.unavailable,
    )
    .await?;
    let (previous_side, echo, error, incomplete_baseline) = match &previous {
        GoalPrevious::None => (None, None, None, false),
        GoalPrevious::IncompleteBaseline(p) => (None, Some(comparison_echo(p)), None, true),
        GoalPrevious::Refused(error) => (None, None, Some(error.clone()), false),
        GoalPrevious::Read(p, plan) => {
            let side = read_side(
                scope,
                query,
                p.period,
                plan,
                p.until,
                query.prev_unavailable,
            )
            .await?;
            (Some(side), Some(comparison_echo(p)), None, false)
        }
    };
    let compare = if error.is_some() {
        CompareMode::None
    } else {
        query.req.compare
    };
    let dimension = query.dimension.to_owned();
    let goal = query.goal.key.clone();
    let search = query.search.map(str::to_owned);
    let (limit, matches_project_timezone) = (query.limit, query.req.matches_project_timezone);
    let breakdown = tokio::task::spawn_blocking(move || {
        breakdown_with_goal(
            RowsQuery {
                form: GoalBreakdownForm {
                    dimension: &dimension,
                    goal: &goal,
                    compare,
                    incomplete_baseline,
                    matches_project_timezone,
                },
                limit,
                search: search.as_deref(),
            },
            current,
            previous_side,
        )
    })
    .await
    .map_err(|_| internal(scope, None, "blocking task lost"))?;
    let mut data = json!({ "breakdown": breakdown });
    if !query.filter.is_empty() {
        data["filters"] = query.filter.to_json();
    }
    if let Some(echo) = echo {
        data["comparison"] = echo;
    }
    Ok((data, error.map(|e| json!([e]))))
}

/// The admitted `getBreakdownReport` with `goal_id`.
pub(super) async fn breakdown_goal_report(
    frame: OverviewFrame<'_>,
    dimension: &str,
    spec: &GoalSpec,
) -> Result<serde_json::Value, ApiError> {
    let OverviewFrame {
        app,
        params,
        org,
        project,
        environment,
        limit,
        ctx,
        req,
        hidden_set,
        _permit,
        mut duration,
        client,
        env_id,
        generation,
        facts,
        plan,
        fresh,
        merged,
        gaps,
        prev,
        prev_interval,
        unavailable,
        days,
        ..
    } = frame;
    let hidden_refs: BTreeSet<&str> = hidden_set.iter().collect();
    let (data, errors) = breakdown_goal_data(
        &BreakdownScope {
            client,
            project,
            environment: env_id,
            generation,
            checkpoint_stream: &app.checkpoint_stream,
            hidden: &hidden_refs,
        },
        &BreakdownGoalQuery {
            dimension,
            limit,
            search: params.search.as_deref(),
            filter: &params.filter,
            goal: spec,
            req: &req,
            bounds: days.bounds(),
            plan: &plan,
            facts: &facts,
            agg_floor: ctx.agg_floor_date,
            raw_floor: ctx.raw_floor_date,
            previous: prev.as_ref(),
            unavailable,
            prev_unavailable: prev_interval.is_some_and(|i| interval_unavailable(i, &merged)),
        },
    )
    .await?;
    let envelope = base_envelope(
        org,
        project,
        environment,
        &req,
        fresh,
        &plan.legacy_metrics_v_days,
        &gaps,
        data,
        errors,
    );
    duration.record();
    Ok(envelope)
}
