//! `getOverviewReport` and `getBreakdownReport` up to their reads: the
//! request validated, refused or admitted, its day facts, freshness and gaps.

use super::goal_cells::report_goal;
use super::queue::{ReportPermit, ReportQueueReject};
use super::series_gaps::{GapScope, gap_hull, read_gaps};
use super::side_totals::side_dates;
use super::staging_floor::with_staging_floor;
use super::{
    DurationGuard, ReportParams, refuse_disallowed_dimension, refuse_disallowed_filters,
    reject_to_api, report_days, report_environment, require_environment, to_query_facts,
};
use crate::error::ApiError;
use crate::http::App;
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_query::{
    CompareMode, DataGap, DayFacts as QueryDayFacts, DaySourceRule, Freshness, GapReason, GoalSpec,
    HiddenPropertyKeys, Interval, OverviewRoute, PeriodPlan, PreviousPeriod, ReportClass,
    ReportDays, ReportQuery, ReportReject, ReportRequest, interval_unavailable, now as report_now,
    overview_route, plan_period, select_for_report, validate_report_query,
};
use metrilark_storage::clickhouse::AnalyticsHttp;
use metrilark_storage::projects::ProjectReportContext;
use metrilark_storage::report_ch::ReportEnvironment;
use std::collections::BTreeMap;

/// An admitted overview or breakdown: what its reads and its envelope need.
/// It holds the organization permit and the duration SLO until the answer.
pub(super) struct OverviewFrame<'a> {
    pub(super) app: &'a App,
    pub(super) params: &'a ReportParams,
    pub(super) org: uuid::Uuid,
    pub(super) project: uuid::Uuid,
    pub(super) environment: &'a str,
    pub(super) limit: u32,
    pub(super) ctx: ProjectReportContext,
    pub(super) req: ReportRequest,
    pub(super) sources: DaySourceRule,
    pub(super) goal_sources: Option<DaySourceRule>,
    pub(super) hidden_set: HiddenPropertyKeys,
    pub(super) _permit: ReportPermit,
    pub(super) duration: DurationGuard,
    pub(super) client: &'a AnalyticsHttp,
    pub(super) env_id: ReportEnvironment,
    pub(super) generation: u64,
    pub(super) facts: BTreeMap<NaiveDate, QueryDayFacts>,
    pub(super) plan: PeriodPlan,
    pub(super) fresh: Freshness,
    pub(super) merged: Vec<(DateTime<Utc>, DateTime<Utc>, GapReason)>,
    pub(super) gaps: Vec<DataGap>,
    pub(super) prev: Option<PreviousPeriod>,
    pub(super) current_interval: Interval,
    pub(super) prev_interval: Option<Interval>,
    pub(super) unavailable: bool,
    /// Day boundaries of the report (timezone history, floor, report zone).
    pub(super) days: ReportDays,
}

/// Validates, refuses and admits an overview (`dimension` none) or a
/// breakdown, then reads its day facts and gaps; the goal of `goal_id`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn admit_overview<'a>(
    app: &'a App,
    repository: &metrilark_storage::projects::PgProjects,
    reader: metrilark_storage::projects::ReportReader<'_>,
    rule: &metrilark_control::authz::Rule,
    org: uuid::Uuid,
    user: uuid::Uuid,
    project: uuid::Uuid,
    view: &metrilark_storage::projects::ProjectView,
    dimension: Option<&str>,
    params: &'a ReportParams,
) -> Result<(OverviewFrame<'a>, Option<GoalSpec>), ApiError> {
    let from = params
        .from
        .as_deref()
        .ok_or_else(|| ApiError::field("query.from", "required"))?;
    let to = params
        .to
        .as_deref()
        .ok_or_else(|| ApiError::field("query.to", "required"))?;
    let environment = require_environment(params.environment.as_deref())?;
    let limit = params.limit.unwrap_or(10);
    if !(1..=1000).contains(&limit) {
        return Err(ApiError::field("query.limit", "invalid_format"));
    }
    if let Some(search) = params.search.as_deref() {
        let len = search.len();
        if !(1..=512).contains(&len) {
            return Err(ApiError::field("query.search", "invalid_format"));
        }
    }
    let goal_id = params
        .goal_id
        .as_deref()
        .map(|raw| {
            crate::dto::parse_id("goal", raw)
                .ok_or_else(|| ApiError::field("query.goal_id", "invalid_format"))
        })
        .transpose()?;

    let ctx = repository
        .report_context(reader, rule, org, project)
        .await
        .map_err(ApiError::from)?;

    let req = validate_report_query(ReportQuery {
        from,
        to,
        timezone: params.timezone.as_deref(),
        compare: params.compare.as_deref(),
        project_timezone: &view.timezone,
        now: report_now(),
    })
    .map_err(reject_to_api)?;

    // An unknown or foreign goal is 404 before any retention verdict,
    // as an unknown funnel is for getFunnelReport.
    let goal = match goal_id {
        Some(goal_id) => Some(report_goal(repository, reader, rule, org, project, goal_id).await?),
        None => None,
    };
    // Route from the request form (ADR-0006 §7), shared with
    // getRangeEstimate. Today/dirty raw does not flip the class. A
    // breakdown with goal_id reads every day raw over both sides
    // (consilium 3-10 Q3), budgeted by its planner.
    let OverviewRoute {
        read_plan,
        sources,
        goal_sources,
    } = overview_route(&req, &params.filters, dimension.is_some(), goal.is_some());
    // A staging report's raw floor is the later of the project's and the
    // staging floor (4-07 S20), read after the request refusals.
    let ctx = with_staging_floor(app, org, environment, ctx).await?;
    // A foreign timezone retains raw from the first report date wholly in
    // retained raw (`ReportDays::report_raw_floor`).
    let days = report_days(&ctx, &req)?;
    let raw_floor = days.report_raw_floor(ctx.raw_floor_date);
    read_plan
        .check_floors(req.period, ctx.agg_floor_date, raw_floor)
        .map_err(reject_to_api)?;

    // Registry / hold refusals before CH so invalid requests never look like 503.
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

    if let Some(dimension) = dimension {
        refuse_disallowed_dimension(
            repository,
            reader,
            rule,
            org,
            project,
            dimension,
            &hidden_set,
            "path.dimension",
        )
        .await?;
    }

    let prev = match req.compare {
        CompareMode::PreviousPeriod => {
            days.bounds()
                .previous_period(req.period, req.now, ctx.first_analytic_date)
        }
        CompareMode::None => None,
    };
    // The paired «today» reads raw up to `until` (S5-0, as a series).
    let paired_raw = prev.as_ref().is_some_and(|p| p.until.is_some());
    let class = read_plan.class(req.period, paired_raw);
    let _permit = app
        .report_queue
        .admit_as(org, user, class == ReportClass::Raw)
        .await
        .map_err(ReportQueueReject::into_api_error)?;
    // Duration SLO on every post-admit exit (incl. CH / env errors).
    let duration = DurationGuard::new(class);

    let Some(client) = app.query_ch.as_ref() else {
        return Err(reject_to_api(ReportReject::unavailable()));
    };

    let env_id = report_environment(
        repository
            .environment_uuid(reader, rule, org, project, environment)
            .await
            .map_err(ApiError::from)?,
        environment,
    )?;

    let generation = u64::try_from(ctx.generation).unwrap_or(1);
    // In a foreign timezone the KPI reads the analytic days around the
    // period too (`side_dates`).
    let fact_dates = side_dates(&days, req.period);
    let (storage_facts, processed_until) = metrilark_storage::report_ch::load_day_facts(
        client,
        project,
        env_id.id,
        generation,
        fact_dates.from,
        fact_dates.to,
        &app.checkpoint_stream,
    )
    .await
    .map_err(|_| reject_to_api(ReportReject::unavailable()))?;

    let facts = to_query_facts(storage_facts);
    let plan = plan_period(req.period, ctx.raw_floor_date, &facts);
    // A raw-path form: `raw_not_retained` clipped by the row budget, then
    // the budget over every day (ADR-0006 §7).
    read_plan
        .check_raw_limits(req.period, raw_floor, &facts)
        .map_err(reject_to_api)?;

    let bounds = days.bounds();
    let fresh = bounds.freshness(processed_until, req.period, req.now);

    let current_interval = bounds
        .actual_interval(req.period, None, req.now)
        .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))?;
    let prev_interval = bounds.comparison_interval(prev.as_ref(), req.now);
    // Gaps around both sides, before any row (S10c).
    let gap_scope = GapScope {
        report: if dimension.is_some() {
            "getBreakdownReport"
        } else {
            "getOverviewReport"
        },
        org,
        project,
        environment: env_id.id,
    };
    let hull = gap_hull(current_interval, prev_interval);
    let merged = read_gaps(repository, reader, rule, gap_scope, hull).await?;
    let gaps = select_for_report(&merged, current_interval, prev_interval);
    let unavailable = interval_unavailable(current_interval, &merged);

    Ok((
        OverviewFrame {
            app,
            params,
            org,
            project,
            environment,
            limit,
            ctx,
            req,
            sources,
            goal_sources,
            hidden_set,
            _permit,
            duration,
            client,
            env_id,
            generation,
            facts,
            plan,
            fresh,
            merged,
            gaps,
            prev,
            current_interval,
            prev_interval,
            unavailable,
            days,
        },
        goal,
    ))
}
