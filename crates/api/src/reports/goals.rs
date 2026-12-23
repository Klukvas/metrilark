//! `getGoalsReport` (3-05 S3): every report goal of the project with its
//! conversion against the visitors of the same day sources.

use super::goal_cells::{load_goal_cells, report_goal_specs};
use super::overview_previous::{PreviousScope, previous_setup};
use super::population_reads::{RawScope, filtered_side};
use super::queue::ReportQueueReject;
use super::series_gaps::{GapScope, gap_hull, read_gaps};
use super::series_reads::SeriesScope;
use super::side_totals::side_dates;
use super::side_totals::{
    KpiSide, PreviousInputs, PreviousKpi, load_previous_kpi, load_side_totals, side_plan,
};
use super::staging_floor::with_staging_floor;
use super::{
    DurationGuard, ReportParams, base_envelope, refuse_disallowed_filters, reject_to_api,
    report_days, report_environment, require_environment, to_query_facts,
};
use crate::error::ApiError;
use crate::http::App;
use axum::http::StatusCode;
use chrono::NaiveDate;
use metrilark_query::{
    CompareMode, GoalDimKey, GoalSpec, GoalsPeriodSide, GoalsRoute, HiddenPropertyKeys,
    ReportClass, ReportFilter, ReportQuery, ReportReject, VisitorsSide, assemble_goals_data,
    comparison_raw_before_floor, goals_baseline, goals_route, interval_unavailable,
    now as report_now, period_dates, plan_period, select_for_report, validate_report_query,
};
use serde_json::json;
use std::collections::BTreeSet;

/// 3-05 S3: getGoalsReport via agg_dim_daily + source_class (ADR-0006 §7).
#[allow(clippy::too_many_arguments)]
pub(super) async fn goals_report(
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
    let from = params
        .from
        .as_deref()
        .ok_or_else(|| ApiError::field("query.from", "required"))?;
    let to = params
        .to
        .as_deref()
        .ok_or_else(|| ApiError::field("query.to", "required"))?;
    let environment = require_environment(params.environment.as_deref())?;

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

    // Goals without filters → aggregates; goal+filter → raw (ADR-0006 §7).
    // `sources`: the visitors denominator; `cell_sources`: the goal cells,
    // raw by report dates in a foreign timezone (metrics.md «Периоды и
    // timezone»), where the conversion is null and only goal_events count.
    let GoalsRoute {
        read_plan,
        sources,
        cell_sources,
    } = goals_route(&req, &params.filters);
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

    let bounds = days.bounds();
    let prev = match req.compare {
        CompareMode::PreviousPeriod => {
            bounds.previous_period(req.period, req.now, ctx.first_analytic_date)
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
    let mut duration = DurationGuard::new(class);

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

    let goals = repository
        .list_goals(reader, rule, org, project)
        .await
        .map_err(ApiError::from)?;

    let generation = u64::try_from(ctx.generation).unwrap_or(1);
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

    let fresh = bounds.freshness(processed_until, req.period, req.now);

    let current_interval = bounds
        .actual_interval(req.period, None, req.now)
        .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))?;
    let prev_interval = bounds.comparison_interval(prev.as_ref(), req.now);
    // Gaps around both sides, before any row (S10c).
    let gap_scope = GapScope {
        report: "getGoalsReport",
        org,
        project,
        environment: env_id.id,
    };
    let hull = gap_hull(current_interval, prev_interval);
    let merged = read_gaps(repository, reader, rule, gap_scope, hull).await?;
    let gaps = select_for_report(&merged, current_interval, prev_interval);
    let unavailable = interval_unavailable(current_interval, &merged);

    let hidden_refs: BTreeSet<&str> = hidden_set.iter().collect();
    let filter = &params.filter;
    let unfiltered = ReportFilter::default();
    let scope = SeriesScope {
        client,
        project,
        env_id,
        generation,
        hidden: &hidden_refs,
        filter: &unfiltered,
    };
    let goal_specs: Vec<GoalSpec> = report_goal_specs(&goals)
        .into_iter()
        .map(|(_, spec)| spec)
        .collect();
    let compared = prev
        .as_ref()
        .filter(|p| req.compare == CompareMode::PreviousPeriod && !p.incomplete_baseline);

    // The visitors denominator reads each day from the goal cells' source:
    // a partial aggregate day raw up to its cut, every day raw when the
    // form needs past raw. A filtered side reads both from the same raw
    // days (3-10 S9).
    let (side, previous, filtered_cells) = if filter.is_empty() {
        let current_plan = side_plan(&days, req.period, ctx.raw_floor_date, &facts);
        let side = load_side_totals(
            &scope,
            &days,
            KpiSide {
                plan: &current_plan,
                span: current_interval,
                unavailable,
                force_raw: sources.force_raw,
            },
        )
        .await?;
        let previous = match compared {
            Some(p) => {
                let until_day = bounds.until_day(p.until);
                let cells_raw_gone = |plan: &metrilark_query::PeriodPlan| {
                    comparison_raw_before_floor(
                        plan,
                        until_day,
                        ctx.raw_floor_date,
                        cell_sources.partial_aggregates_need_raw,
                        cell_sources.force_raw,
                    )
                };
                let inputs = PreviousInputs {
                    req: &req,
                    previous: p,
                    agg_floor: ctx.agg_floor_date,
                    raw_floor: ctx.raw_floor_date,
                    merged: &merged,
                    force_raw: sources.force_raw,
                    checkpoint_stream: &app.checkpoint_stream,
                };
                Some(load_previous_kpi(&scope, &days, inputs, cells_raw_gone).await?)
            }
            None => None,
        };
        (side, previous, None)
    } else {
        let raw_scope = RawScope {
            client,
            project,
            env_id,
            generation,
            hidden: &hidden_refs,
        };
        let goal_keys: Vec<GoalDimKey> = goal_specs.iter().map(|spec| spec.key.clone()).collect();
        let current = filtered_side(
            raw_scope,
            filter,
            (&req, bounds),
            &plan,
            None,
            unavailable,
            &goal_keys,
        )
        .await?;
        let setup = match compared {
            Some(p) => {
                let previous_scope = PreviousScope {
                    app,
                    client,
                    project,
                    env_id,
                    generation,
                    ctx: &ctx,
                    interval: prev_interval,
                    gaps: &merged,
                };
                let rules = [Some(sources), Some(cell_sources)];
                Some(previous_setup(previous_scope, &days, &req, p, rules).await?)
            }
            None => None,
        };
        let (previous, previous_cells) = match setup {
            Some(setup) if setup.refusal.is_none() => {
                let read = filtered_side(
                    raw_scope,
                    filter,
                    (&setup.req, bounds),
                    &setup.plan,
                    setup.until,
                    setup.unavailable,
                    &goal_keys,
                )
                .await?;
                let kpi = PreviousKpi {
                    plan: setup.plan,
                    totals: Some(read.side),
                    error: None,
                };
                (Some(kpi), read.goal_cells)
            }
            Some(setup) => {
                let kpi = PreviousKpi {
                    plan: setup.plan,
                    totals: None,
                    error: setup.refusal,
                };
                (Some(kpi), Vec::new())
            }
            None => (None, Vec::new()),
        };
        (
            current.side,
            previous,
            Some((current.goal_cells, previous_cells)),
        )
    };
    let (filtered_cells, filtered_previous_cells) = filtered_cells.unzip();
    let compare_error = previous.as_ref().and_then(|kpi| kpi.error.clone());
    let prev_side = previous.as_ref().and_then(|kpi| kpi.totals);

    let current_cells = if let Some(cells) = filtered_cells {
        cells
    } else {
        load_goal_cells(
            client,
            project,
            env_id,
            generation,
            &req,
            bounds,
            &plan,
            None,
            &hidden_refs,
            cell_sources.force_raw,
            &goal_specs,
        )
        .await?
    };

    let prev_unavailable = prev_interval.is_some_and(|i| interval_unavailable(i, &merged));
    let prev_cells = match (&prev, &previous) {
        _ if filtered_previous_cells.is_some() => filtered_previous_cells.unwrap_or_default(),
        (Some(p), Some(kpi)) if compare_error.is_none() && !prev_unavailable => {
            let prev_req = metrilark_query::ReportRequest {
                period: p.period,
                compare: CompareMode::None,
                ..req.clone()
            };
            load_goal_cells(
                client,
                project,
                env_id,
                generation,
                &prev_req,
                bounds,
                &kpi.plan,
                p.until,
                &hidden_refs,
                cell_sources.force_raw,
                &goal_specs,
            )
            .await?
        }
        _ => Vec::new(),
    };

    let current_days: Vec<NaiveDate> = plan.days.iter().map(|d| d.date).collect();
    let prev_days: Vec<NaiveDate> = prev
        .as_ref()
        .filter(|p| !p.incomplete_baseline)
        .map(|p| period_dates(p.period))
        .unwrap_or_default();

    let current_side = GoalsPeriodSide {
        cells: &current_cells,
        days: &current_days,
        unavailable,
        visitors: VisitorsSide {
            visitors: side.totals.visitors,
            unavailable: side.unavailable,
        },
    };
    let baseline = goals_baseline(
        req.compare,
        prev.as_ref(),
        compare_error.is_some(),
        prev_side.map(|s| GoalsPeriodSide {
            cells: &prev_cells,
            days: &prev_days,
            unavailable: prev_unavailable,
            visitors: VisitorsSide {
                visitors: s.totals.visitors,
                unavailable: s.unavailable,
            },
        }),
    );
    let mut data = assemble_goals_data(
        &goal_specs,
        current_side,
        &baseline,
        req.matches_project_timezone,
    );
    if !filter.is_empty() {
        data["filters"] = filter.to_json();
    }

    let errors = compare_error.map(|e| json!([e]));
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
