//! `getTimeseriesReport` (3-10 S1–S3): `hour`, `day`, `week` and `month`,
//! with or without `goal_id`.
//!
//! The same limits, queue, `report_class`, scope and typed errors as the
//! overview (3-04). Hourly points (S2): counters and visits from `agg_15m`
//! or raw buckets, hourly visitors unique within the hour from raw only.
//! A goal (S3) is counted from the same day sources as its visitors
//! denominator (3-05 goals rule); by report dates in a foreign timezone;
//! hourly from raw only. `filter` passes every check and is then answered
//! 503 until S9 builds it: a series is never answered without its effect.

use super::goal_cells::report_goal;
use super::queue::ReportQueueReject;
use super::series_gaps::{GapScope, read_gaps, series_gap_hull};
use super::series_reads::{SeriesInputs, SeriesReadings, SeriesScope, build_series, read_side};
use super::staging_floor::with_staging_floor;
use super::{
    DurationGuard, ReportParams, base_envelope, refuse_disallowed_filters, reject_to_api,
    report_days, require_environment, timezone_history_from_ctx, to_query_facts,
};
use crate::error::ApiError;
use crate::http::App;
use axum::http::StatusCode;
use metrilark_query::GoalDimKey;
use metrilark_query::timeseries::{
    HOUR_MAX_DAYS, PreviousSide, SeriesError, SeriesGoals, SeriesInterval, SeriesRoute, SideKind,
    is_goal_metric, parse_metric,
};
use metrilark_query::{
    HiddenPropertyKeys, ReportClass, ReportQuery, ReportReject, ReportRequest, TimeseriesRoute,
    now as report_now, timeseries_route, validate_report_query,
};
use metrilark_storage::projects::ProjectReportContext;
use serde_json::json;
use std::collections::BTreeSet;

/// Validated series parameters.
pub(super) struct SeriesQuery<'a> {
    pub environment: &'a str,
    pub metric: &'static str,
    pub interval: SeriesInterval,
    pub req: ReportRequest,
}

/// The series' own 422s (`getRangeEstimate` answers the same, Q2).
pub(super) fn series_query<'a>(
    params: &'a ReportParams,
    project_timezone: &str,
) -> Result<SeriesQuery<'a>, ApiError> {
    let from = params
        .from
        .as_deref()
        .ok_or_else(|| ApiError::field("query.from", "required"))?;
    let to = params
        .to
        .as_deref()
        .ok_or_else(|| ApiError::field("query.to", "required"))?;
    let environment = require_environment(params.environment.as_deref())?;
    let metric = parse_metric(params.metric.as_deref()).map_err(reject_to_api)?;
    let interval = SeriesInterval::parse(params.interval.as_deref()).map_err(reject_to_api)?;
    let req = validate_report_query(ReportQuery {
        from,
        to,
        timezone: params.timezone.as_deref(),
        compare: params.compare.as_deref(),
        project_timezone,
        now: report_now(),
    })
    .map_err(reject_to_api)?;
    if is_goal_metric(metric) && params.goal_id.is_none() {
        return Err(ApiError::field("query.goal_id", "required"));
    }
    if interval == SeriesInterval::Hour && req.period.day_count() > HOUR_MAX_DAYS {
        return Err(ApiError {
            details: Some(json!({"fields": [{"path": "query.interval", "code": "not_allowed"}]})),
            ..ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query")
        });
    }
    Ok(SeriesQuery {
        environment,
        metric,
        interval,
        req,
    })
}

/// `goal_id` of the query: 422 for a malformed one.
pub(super) fn goal_id_param(params: &ReportParams) -> Result<Option<uuid::Uuid>, ApiError> {
    params
        .goal_id
        .as_deref()
        .map(|raw| {
            crate::dto::parse_id("goal", raw)
                .ok_or_else(|| ApiError::field("query.goal_id", "invalid_format"))
        })
        .transpose()
}

/// What the series (or its estimate) is planned from.
pub(super) fn series_inputs(
    query: &SeriesQuery<'_>,
    ctx: &ProjectReportContext,
    series: SeriesRoute,
    goal: Option<GoalDimKey>,
) -> Result<SeriesInputs, ApiError> {
    Ok(SeriesInputs {
        req: query.req.clone(),
        history: timezone_history_from_ctx(ctx).map_err(|_| internal())?,
        floor: ctx.timezone_floor_date.zip(ctx.timezone_floor_day_start),
        metric: query.metric,
        interval: query.interval,
        first_analytic_date: ctx.first_analytic_date,
        agg_floor: ctx.agg_floor_date,
        raw_floor: ctx.raw_floor_date,
        force_raw: series.force_raw,
        goal,
    })
}

pub(super) fn internal() -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
}

pub(super) fn series_error(error: SeriesError) -> ApiError {
    match error {
        SeriesError::Reject(reject) => reject_to_api(reject),
        SeriesError::Boundary => internal(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn timeseries_report(
    app: &App,
    repository: &metrilark_storage::projects::PgProjects,
    reader: metrilark_storage::projects::ReportReader<'_>,
    rule: &metrilark_control::authz::Rule,
    org: uuid::Uuid,
    user: uuid::Uuid,
    project: uuid::Uuid,
    view: &metrilark_storage::projects::ProjectView,
    params: &ReportParams,
) -> Result<serde_json::Value, ApiError> {
    let query = series_query(params, &view.timezone)?;
    let goal_id = goal_id_param(params)?;
    let req = &query.req;
    let ctx = repository
        .report_context(reader, rule, org, project)
        .await
        .map_err(ApiError::from)?;
    // An unknown or foreign goal is 404 before any retention verdict.
    let goal = match goal_id {
        Some(goal_id) => Some(report_goal(repository, reader, rule, org, project, goal_id).await?),
        None => None,
    };

    // Route from the request form (ADR-0006 §7, консилиум 3-10 Q1), shared
    // with getRangeEstimate: `raw_not_retained` and the budget come before
    // any raw read.
    let TimeseriesRoute { read_plan, series } = timeseries_route(
        req,
        &params.filters,
        query.metric,
        query.interval,
        goal.is_some(),
    );
    // A staging report's raw floor is the later of the project's and the
    // staging floor (4-07 S20), read after the request refusals.
    let ctx = with_staging_floor(app, org, query.environment, ctx).await?;
    let inputs = series_inputs(&query, &ctx, series, goal.map(|goal| goal.key))?;
    let setup = inputs.setup();
    // A foreign timezone retains raw from the first report date wholly in
    // retained raw (`ReportDays::report_raw_floor`).
    let days = report_days(&ctx, req)?;
    let raw_floor = days.report_raw_floor(ctx.raw_floor_date);
    read_plan
        .check_floors(req.period, ctx.agg_floor_date, raw_floor)
        .map_err(reject_to_api)?;
    let hidden = repository
        .hidden_property_keys(reader, rule, org, project)
        .await
        .map_err(ApiError::from)?;
    let hidden_set: HiddenPropertyKeys = hidden.into_iter().collect();
    refuse_disallowed_filters(
        repository,
        reader,
        rule,
        org,
        project,
        &params.filters,
        &hidden_set,
    )
    .await?;

    let previous = setup.previous_period();
    let class = read_plan.class(req.period, setup.reads_paired_today(previous.as_ref()));
    let _permit = app
        .report_queue
        .admit_as(org, user, class == ReportClass::Raw)
        .await
        .map_err(ReportQueueReject::into_api_error)?;
    let mut duration = DurationGuard::new(class);

    let Some(client) = app.query_ch.as_ref() else {
        return Err(reject_to_api(ReportReject::unavailable()));
    };
    let env_id = super::report_environment(
        repository
            .environment_uuid(reader, rule, org, project, query.environment)
            .await
            .map_err(ApiError::from)?,
        query.environment,
    )?;
    let hidden_refs: BTreeSet<&str> = hidden_set.iter().collect();
    let scope = SeriesScope {
        client,
        project,
        env_id,
        generation: u64::try_from(ctx.generation).unwrap_or(1),
        hidden: &hidden_refs,
        filter: &params.filter,
    };
    let fact_dates = setup.fact_dates(previous.as_ref()).ok_or_else(internal)?;
    let (storage_facts, processed_until) = metrilark_storage::report_ch::load_day_facts(
        client,
        project,
        env_id.id,
        scope.generation,
        fact_dates.from,
        fact_dates.to,
        &app.checkpoint_stream,
    )
    .await
    .map_err(|_| reject_to_api(ReportReject::unavailable()))?;
    let facts = to_query_facts(storage_facts);
    read_plan
        .check_raw_limits(req.period, raw_floor, &facts)
        .map_err(reject_to_api)?;
    let plan = setup.plan(previous, &facts).map_err(series_error)?;
    // Gaps around the sides it reads, before any of its rows (S10c).
    let gap_scope = GapScope {
        report: "getTimeseriesReport",
        org,
        project,
        environment: env_id.id,
    };
    let gaps = read_gaps(repository, reader, rule, gap_scope, series_gap_hull(&plan)).await?;
    let (current, current_goal) =
        read_side(&scope, &setup, &plan, SideKind::Current, req.period).await?;
    let previous_read = match &plan.previous {
        PreviousSide::Read(p, _) => {
            Some(read_side(&scope, &setup, &plan, SideKind::Previous, p.period).await?)
        }
        _ => None,
    };
    let (previous, previous_goal) = previous_read.unzip();
    let readings = SeriesReadings {
        current,
        previous,
        goals: SeriesGoals {
            current: current_goal,
            previous: previous_goal,
        },
    };
    let built = build_series(inputs, plan, gaps, readings, processed_until).await?;

    let mut data = json!({ "timeseries": built.timeseries });
    if !params.filter.is_empty() {
        data["filters"] = params.filter.to_json();
    }
    if let Some(comparison) = built.comparison {
        data["comparison"] = comparison;
    }
    let envelope = base_envelope(
        org,
        project,
        query.environment,
        req,
        built.freshness,
        &built.legacy_days,
        &built.data_gaps,
        data,
        built.compare_error.map(|e| json!([e])),
    );
    duration.record();
    Ok(envelope)
}
