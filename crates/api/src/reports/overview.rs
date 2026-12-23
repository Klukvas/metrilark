//! `getOverviewReport` (3-04; `goal_id` 3-05): the KPI of the period and
//! of the previous one, with the goal's conversion when asked.

use super::base_envelope;
use super::filtered_overview::{PreviousSide, SideInput, filtered_overview_sides};
use super::goal_cells::load_goal_cells;
use super::overview_frame::OverviewFrame;
use super::overview_previous::{PreviousScope, previous_setup};
use super::population_reads::RawScope;
use super::series_reads::SeriesScope;
use super::side_totals::{
    KpiSide, PreviousInputs, PreviousKpi, load_previous_kpi, load_side_totals, side_plan,
};
use crate::error::ApiError;
use chrono::NaiveDate;
use metrilark_query::{
    CompareMode, GoalDimKey, GoalSpec, GoalsPeriodSide, ReportFilter, VisitorsSide,
    assemble_metrics, comparison_echo, comparison_raw_before_floor, goals_baseline,
    interval_unavailable, overview_metrics_with_goal, period_dates,
};
use serde_json::json;
use std::collections::BTreeSet;

/// The admitted `getOverviewReport`, with the goal of `goal_id`.
pub(super) async fn overview_report(
    frame: OverviewFrame<'_>,
    goal: Option<GoalSpec>,
) -> Result<serde_json::Value, ApiError> {
    let OverviewFrame {
        app,
        params,
        org,
        project,
        environment,
        ctx,
        req,
        sources,
        goal_sources,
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
        current_interval,
        prev_interval,
        unavailable,
        days,
        ..
    } = frame;
    // --- overview KPI ---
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
    let bounds = days.bounds();
    let compared = prev
        .as_ref()
        .filter(|p| req.compare == CompareMode::PreviousPeriod && !p.incomplete_baseline);

    // A filtered overview plans both sides before its first raw row; one
    // exact value reads aggregates where the route allows (3-10 S9-1).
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
                let goal_raw_gone = |plan: &metrilark_query::PeriodPlan| {
                    goal_sources.is_some_and(|rule| {
                        comparison_raw_before_floor(
                            plan,
                            until_day,
                            ctx.raw_floor_date,
                            rule.partial_aggregates_need_raw,
                            rule.force_raw,
                        )
                    })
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
                Some(load_previous_kpi(&scope, &days, inputs, goal_raw_gone).await?)
            }
            None => None,
        };
        (side, previous, None)
    } else {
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
                let rules = [Some(sources), goal_sources];
                Some(previous_setup(previous_scope, &days, &req, p, rules).await?)
            }
            None => None,
        };
        let raw_scope = RawScope {
            client,
            project,
            env_id,
            generation,
            hidden: &hidden_refs,
        };
        let goal_keys: Vec<GoalDimKey> = goal.iter().map(|spec| spec.key.clone()).collect();
        let current = SideInput {
            req: &req,
            bounds,
            plan: &plan,
            facts: &facts,
            until: None,
            unavailable,
        };
        let previous_input = setup
            .as_ref()
            .filter(|setup| setup.refusal.is_none())
            .map(|setup| SideInput {
                req: &setup.req,
                bounds,
                plan: &setup.plan,
                facts: &setup.facts,
                until: setup.until,
                unavailable: setup.unavailable,
            });
        let aggregate = filter.aggregate_form().filter(|_| !sources.force_raw);
        let (current, previous_side) = filtered_overview_sides(
            raw_scope,
            filter,
            aggregate.as_ref(),
            current,
            previous_input,
            ctx.raw_floor_date,
            &goal_keys,
        )
        .await?;
        let (previous, previous_cells) = match (setup, previous_side) {
            (Some(setup), Some(PreviousSide::Read(read))) => {
                let kpi = PreviousKpi {
                    plan: setup.plan,
                    totals: Some(read.side),
                    error: None,
                };
                (Some(kpi), read.goal_cells)
            }
            (Some(setup), refused) => {
                let error = match refused {
                    Some(PreviousSide::Refused(refusal)) => Some(refusal),
                    _ => setup.refusal,
                };
                let kpi = PreviousKpi {
                    plan: setup.plan,
                    totals: None,
                    error,
                };
                (Some(kpi), Vec::new())
            }
            (None, _) => (None, Vec::new()),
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
    let comparison_json = prev
        .as_ref()
        .filter(|_| req.compare == CompareMode::PreviousPeriod)
        .map(comparison_echo);
    let prev_unavailable = prev_interval.is_some_and(|i| interval_unavailable(i, &merged));
    let prev_goal_cells = match (&goal, goal_sources, &prev, &previous) {
        _ if filtered_previous_cells.is_some() => filtered_previous_cells.unwrap_or_default(),
        (Some(spec), Some(rule), Some(p), Some(kpi))
            if compare_error.is_none() && !prev_unavailable =>
        {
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
                rule.force_raw,
                std::slice::from_ref(spec),
            )
            .await?
        }
        _ => Vec::new(),
    };

    let incomplete_baseline = prev.as_ref().is_some_and(|p| p.incomplete_baseline);
    let metrics = if compare_error.is_some() {
        assemble_metrics(
            side,
            None,
            CompareMode::None,
            false,
            req.matches_project_timezone,
        )
    } else {
        assemble_metrics(
            side,
            prev_side,
            req.compare,
            incomplete_baseline,
            req.matches_project_timezone,
        )
    };
    let metrics = match (&goal, goal_sources) {
        (Some(spec), Some(rule)) => {
            let current_cells = if let Some(cells) = filtered_cells {
                cells
            } else if unavailable {
                Vec::new()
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
                    rule.force_raw,
                    std::slice::from_ref(spec),
                )
                .await?
            };
            let current_days: Vec<NaiveDate> = plan.days.iter().map(|d| d.date).collect();
            let prev_days: Vec<NaiveDate> = prev
                .as_ref()
                .filter(|p| !p.incomplete_baseline)
                .map(|p| period_dates(p.period))
                .unwrap_or_default();
            let baseline = goals_baseline(
                req.compare,
                prev.as_ref(),
                compare_error.is_some(),
                prev_side.map(|s| GoalsPeriodSide {
                    cells: &prev_goal_cells,
                    days: &prev_days,
                    unavailable: prev_unavailable,
                    visitors: VisitorsSide {
                        visitors: s.totals.visitors,
                        unavailable: s.unavailable,
                    },
                }),
            );
            overview_metrics_with_goal(
                metrics,
                spec,
                GoalsPeriodSide {
                    cells: &current_cells,
                    days: &current_days,
                    unavailable,
                    visitors: VisitorsSide {
                        visitors: side.totals.visitors,
                        unavailable: side.unavailable,
                    },
                },
                &baseline,
                req.matches_project_timezone,
            )
        }
        _ => metrics,
    };

    let mut data = json!({ "metrics": metrics });
    if let Some(c) = comparison_json
        && compare_error.is_none()
        && req.compare == CompareMode::PreviousPeriod
    {
        data["comparison"] = c;
    }
    // The applied groups (metrics.md «Фильтры»); hidden keys also echo `[]`.
    if !filter.is_empty() || !hidden_set.is_empty() {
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
