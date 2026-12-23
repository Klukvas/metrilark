//! `getRangeEstimate` (3-10 S5, консилиум Q4): whether a report's period
//! passes its limits, by the report's own route and budget functions.
//!
//! The request is validated as the report validates it (the same 422s and
//! 404s, Q2). The estimate reads the `agg_day` markers, so without
//! ClickHouse it is 503 whatever the floors say. It takes a non-raw permit
//! of the organization queue and writes no `report_class` duration.

use super::estimate_overview::{FilteredOverview, filtered_overview_limits};
use super::goal_cells::report_goal;
use super::queue::ReportQueueReject;
use super::series_reads::SeriesInputs;
use super::staging_floor::with_staging_floor;
use super::timeseries::{
    SeriesQuery, goal_id_param, internal, series_error, series_inputs, series_query,
};
use super::{
    ReportParams, refuse_disallowed_dimension, refuse_disallowed_filters, reject_to_api,
    report_days, require_environment, to_query_facts,
};
use crate::error::ApiError;
use crate::http::{App, Session};
use axum::{
    Json,
    response::{IntoResponse, Response},
};
use chrono::NaiveDate;
use metrilark_query::breakdown_goal::{Floors, plan_goal_previous};
use metrilark_query::timeseries::SeriesInterval;
use metrilark_query::{
    CompareMode, DayFacts, EstimateInputs, HiddenPropertyKeys, Period, PreviousPeriod, ReportQuery,
    ReportReject, ReportRequest, ReportRoute, RouteForm, RouteReport, estimate_limits,
    now as report_now, overview_route, plan_period, range_estimate, report_route, series_limits,
    timeseries_route, validate_report_query,
};
use metrilark_storage::projects::{PgProjects, ProjectReportContext};
use std::collections::BTreeMap;

/// Who asks, about which project.
pub(super) struct EstimateScope<'a> {
    pub app: &'a App,
    pub repository: &'a PgProjects,
    pub session: &'a Session,
    pub rule: &'a metrilark_control::authz::Rule,
    pub org: uuid::Uuid,
    pub project: uuid::Uuid,
    pub view: &'a metrilark_storage::projects::ProjectView,
}

/// The validated request: everything the route and the limits need.
struct EstimateRequest<'a> {
    report: RouteReport,
    environment: &'a str,
    req: ReportRequest,
    goal: Option<metrilark_query::GoalSpec>,
    series: Option<(&'static str, SeriesInterval)>,
}

fn required<'a>(value: Option<&'a str>, path: &'static str) -> Result<&'a str, ApiError> {
    value.ok_or_else(|| ApiError::field(path, "required"))
}

async fn validate<'a>(
    scope: &EstimateScope<'_>,
    params: &'a ReportParams,
) -> Result<EstimateRequest<'a>, ApiError> {
    let report = RouteReport::parse(required(params.report.as_deref(), "query.report")?)
        .ok_or_else(|| ApiError::field("query.report", "invalid_format"))?;
    let (environment, req, series) = if report == RouteReport::Timeseries {
        let query = series_query(params, &scope.view.timezone)?;
        let series = Some((query.metric, query.interval));
        (query.environment, query.req, series)
    } else {
        let from = required(params.from.as_deref(), "query.from")?;
        let to = required(params.to.as_deref(), "query.to")?;
        let environment = require_environment(params.environment.as_deref())?;
        let req = validate_report_query(ReportQuery {
            from,
            to,
            timezone: params.timezone.as_deref(),
            compare: params.compare.as_deref(),
            project_timezone: &scope.view.timezone,
            now: report_now(),
        })
        .map_err(reject_to_api)?;
        (environment, req, None)
    };
    match report {
        RouteReport::Breakdown => {
            let dimension = required(params.dimension.as_deref(), "query.dimension")?;
            if metrilark_query::scope_of(dimension).is_none() {
                return Err(ApiError::field("query.dimension", "invalid_format"));
            }
        }
        RouteReport::Funnel => {
            let raw = required(params.funnel_id.as_deref(), "query.funnel_id")?;
            let funnel_id = crate::dto::parse_id("fnl", raw)
                .ok_or_else(|| ApiError::field("query.funnel_id", "invalid_format"))?;
            scope
                .repository
                .get_funnel(
                    &scope.session.digest,
                    scope.rule,
                    scope.org,
                    scope.project,
                    funnel_id,
                )
                .await
                .map_err(ApiError::from)?;
        }
        _ => {}
    }
    // Only the reports that take `goal_id` look it up (404 for a foreign one).
    let takes_goal = matches!(
        report,
        RouteReport::Overview | RouteReport::Breakdown | RouteReport::Timeseries
    );
    let goal = match goal_id_param(params)?.filter(|_| takes_goal) {
        Some(goal_id) => Some(
            report_goal(
                scope.repository,
                (&scope.session.digest).into(),
                scope.rule,
                scope.org,
                scope.project,
                goal_id,
            )
            .await?,
        ),
        None => None,
    };
    Ok(EstimateRequest {
        report,
        environment,
        req,
        goal,
        series,
    })
}

/// Filter keys and a `prop:` dimension the report would refuse (422); the
/// project's hidden keys otherwise.
async fn refuse_disallowed(
    scope: &EstimateScope<'_>,
    params: &ReportParams,
) -> Result<HiddenPropertyKeys, ApiError> {
    let hidden: HiddenPropertyKeys = scope
        .repository
        .hidden_property_keys(&scope.session.digest, scope.rule, scope.org, scope.project)
        .await
        .map_err(ApiError::from)?
        .into_iter()
        .collect();
    refuse_disallowed_filters(
        scope.repository,
        (&scope.session.digest).into(),
        scope.rule,
        scope.org,
        scope.project,
        &params.filters,
        &hidden,
    )
    .await?;
    if let Some(dimension) = params.dimension.as_deref() {
        refuse_disallowed_dimension(
            scope.repository,
            (&scope.session.digest).into(),
            scope.rule,
            scope.org,
            scope.project,
            dimension,
            &hidden,
            "query.dimension",
        )
        .await?;
    }
    Ok(hidden)
}

/// The series a `report = timeseries` estimate plans, as the report does.
fn series_of(
    request: &EstimateRequest<'_>,
    params: &ReportParams,
    ctx: &ProjectReportContext,
) -> Result<Option<SeriesInputs>, ApiError> {
    let Some((metric, interval)) = request.series else {
        return Ok(None);
    };
    let req = &request.req;
    let timeseries_plan = timeseries_route(
        req,
        &params.filters,
        metric,
        interval,
        request.goal.is_some(),
    );
    let query = SeriesQuery {
        environment: request.environment,
        metric,
        interval,
        req: req.clone(),
    };
    let goal = request.goal.as_ref().map(|goal| goal.key.clone());
    series_inputs(&query, ctx, timeseries_plan.series, goal).map(Some)
}

/// Analytic dates whose markers the limits need: the main period, and the
/// previous one when a two-sided planner counts it (a series: its own
/// sides, with the foreign-timezone margin).
fn fact_dates(
    request: &EstimateRequest<'_>,
    ctx: &ProjectReportContext,
    series: Option<&SeriesInputs>,
) -> Result<Period, ApiError> {
    if let Some(inputs) = series {
        let setup = inputs.setup();
        return setup
            .fact_dates(setup.previous_period().as_ref())
            .ok_or_else(internal);
    }
    let req = &request.req;
    let previous = previous_period(req, ctx)?;
    Ok(Period {
        from: previous.map_or(req.period.from, |p| p.period.from.min(req.period.from)),
        to: req.period.to,
    })
}

/// The previous period as the report pairs it: on the days of the
/// timezone history (`ReportDays`).
fn previous_period(
    req: &ReportRequest,
    ctx: &ProjectReportContext,
) -> Result<Option<PreviousPeriod>, ApiError> {
    if req.compare != CompareMode::PreviousPeriod {
        return Ok(None);
    }
    let days = report_days(ctx, req)?;
    Ok(days
        .bounds()
        .previous_period(req.period, req.now, ctx.first_analytic_date))
}

/// The limits of a two-sided raw budget, by the report's own planner.
fn both_sides(
    req: &ReportRequest,
    ctx: &ProjectReportContext,
    series: Option<&SeriesInputs>,
    facts: &BTreeMap<NaiveDate, DayFacts>,
) -> Result<Result<(), ReportReject>, ApiError> {
    if let Some(inputs) = series {
        return series_limits(&inputs.setup(), facts).map_err(series_error);
    }
    // A breakdown with goal_id (консилиум 3-10 Q3).
    let floors = Floors {
        agg: ctx.agg_floor_date,
        raw: ctx.raw_floor_date,
    };
    let plan = plan_period(req.period, ctx.raw_floor_date, facts);
    let previous = previous_period(req, ctx)?;
    Ok(plan_goal_previous(req, (&plan, facts), previous.map(|p| (p, facts)), floors).map(|_| ()))
}

pub(super) async fn range_estimate_report(
    scope: &EstimateScope<'_>,
    params: &ReportParams,
) -> Result<Response, ApiError> {
    let request = validate(scope, params).await?;
    let ctx = scope
        .repository
        .report_context(&scope.session.digest, scope.rule, scope.org, scope.project)
        .await
        .map_err(ApiError::from)?;
    let hidden = refuse_disallowed(scope, params).await?;
    // A staging report's raw floor is the later of the project's and the
    // staging floor (4-07 S20), read after the request refusals.
    let ctx = with_staging_floor(scope.app, scope.org, request.environment, ctx).await?;
    let read_plan: ReportRoute = report_route(&RouteForm {
        report: request.report,
        req: &request.req,
        filters: &params.filters,
        goal: request.goal.is_some(),
        series: request.series,
    });

    // Markers only: a non-raw permit, no `report_class` duration (Q4).
    let _permit = scope
        .app
        .report_queue
        .admit_as(scope.org, scope.session.view.user.id, false)
        .await
        .map_err(ReportQueueReject::into_api_error)?;
    let Some(client) = scope.app.query_ch.as_ref() else {
        return Err(reject_to_api(ReportReject::unavailable()));
    };
    let env_id = scope
        .repository
        .environment_uuid(
            &scope.session.digest,
            scope.rule,
            scope.org,
            scope.project,
            request.environment,
        )
        .await
        .map_err(ApiError::from)?;
    let series = series_of(&request, params, &ctx)?;
    let dates = fact_dates(&request, &ctx, series.as_ref())?;
    let (storage_facts, _) = metrilark_storage::report_ch::load_day_facts(
        client,
        scope.project,
        env_id,
        u64::try_from(ctx.generation).unwrap_or(1),
        dates.from,
        dates.to,
        &scope.app.checkpoint_stream,
    )
    .await
    .map_err(|_| reject_to_api(ReportReject::unavailable()))?;
    let facts = to_query_facts(storage_facts);
    let verdict = estimate_limits(
        &read_plan,
        EstimateInputs {
            period: request.req.period,
            agg_floor: ctx.agg_floor_date,
            // In a foreign timezone, the report's own floor in report dates.
            raw_floor: report_days(&ctx, &request.req)?.report_raw_floor(ctx.raw_floor_date),
            facts: &facts,
        },
        || both_sides(&request.req, &ctx, series.as_ref(), &facts),
    )?;
    // A filtered overview decides its side's route by the data (D1).
    let (read_plan, verdict) = match verdict {
        Ok(()) if request.report == RouteReport::Overview && !params.filter.is_empty() => {
            let sources =
                overview_route(&request.req, &params.filters, false, request.goal.is_some())
                    .sources;
            let overview = FilteredOverview {
                ctx: &ctx,
                req: &request.req,
                environment: request.environment,
                env_id,
                client,
                hidden: &hidden,
                facts: &facts,
                filter: &params.filter,
                force_raw: sources.force_raw,
            };
            let (side, reads_raw) = filtered_overview_limits(scope, overview).await?;
            let read_plan = ReportRoute {
                raw_path: read_plan.raw_path || reads_raw,
                ..read_plan
            };
            (read_plan, side)
        }
        verdict => (read_plan, verdict),
    };
    let estimate = range_estimate(request.report, &read_plan, verdict).map_err(reject_to_api)?;
    Ok(Json(estimate).into_response())
}
