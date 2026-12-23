//! `getBreakdownReport` without `goal_id` (3-04): one dimension's top
//! values over aggregates and raw by day, with the previous period's.

use super::breakdown_sides::{BreakdownReads, PreviousBreakdown, PreviousBudget, SideRead};
use super::overview_frame::OverviewFrame;
use super::population_reads::RawScope;
use super::side_totals::side_plan;
use super::{base_envelope, reject_to_api};
use crate::error::ApiError;
use metrilark_query::{
    CompareMode, assemble_breakdown, check_raw_budget, comparison_echo, fold_breakdown,
    interval_unavailable,
};
use serde_json::json;
use std::collections::BTreeSet;

/// Values kept on the previous side so `row.previous` looks up the real
/// previous total, not the prior top-K.
const PREVIOUS_FOLD_CAP: usize = 1000;

/// The admitted `getBreakdownReport` without `goal_id`.
pub(super) async fn breakdown_report(
    frame: OverviewFrame<'_>,
    dimension: &str,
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
        current_interval,
        prev_interval,
        unavailable,
        days,
        ..
    } = frame;
    let hidden_refs: BTreeSet<&str> = hidden_set.iter().collect();
    let search = params.search.as_deref();
    let filter = &params.filter;
    let reads = BreakdownReads {
        scope: RawScope {
            client,
            project,
            env_id,
            generation,
            hidden: &hidden_refs,
        },
        filter,
        dimension,
        days: &days,
        checkpoint_stream: &app.checkpoint_stream,
    };
    // The analytic days that can hold an instant of the period.
    let read_plan = side_plan(&days, req.period, ctx.raw_floor_date, &facts);
    // A foreign side reads the analytic days around its period raw: budget
    // them, then the previous side with it, before any row (S10c review A).
    let current_rows = if unavailable {
        0
    } else {
        reads.foreign_raw_rows(&read_plan, current_interval, &facts)?
    };
    check_raw_budget(req.period, current_rows).map_err(reject_to_api)?;
    let prev_unavailable = prev_interval.is_some_and(|i| interval_unavailable(i, &merged));
    // The previous side's floors refuse it before a row of either side.
    let budget = PreviousBudget {
        unavailable: prev_unavailable,
        current_rows,
    };
    let previous = reads
        .plan_previous(&req, prev.as_ref(), &ctx, budget)
        .await?;
    let current_fold = if unavailable {
        fold_breakdown(&[], limit as usize, search)
    } else {
        let side = SideRead {
            req: &req,
            plan: &read_plan,
            until: None,
            span: Some(current_interval),
        };
        fold_breakdown(&reads.side_days(side).await?, limit as usize, search)
    };

    let (prev_fold, comparison_json, compare_error, incomplete_baseline) = match previous {
        PreviousBreakdown::None => (None, None, None, false),
        PreviousBreakdown::IncompleteBaseline(p) => (None, Some(comparison_echo(&p)), None, true),
        PreviousBreakdown::Refused(error) => (None, None, Some(error), false),
        PreviousBreakdown::Read {
            previous: p,
            plan,
            span,
        } => {
            let days = if prev_unavailable {
                Vec::new()
            } else {
                let side_req = metrilark_query::ReportRequest {
                    period: p.period,
                    compare: CompareMode::None,
                    ..req.clone()
                };
                let side = SideRead {
                    req: &side_req,
                    plan: &plan,
                    until: p.until,
                    span,
                };
                reads.side_days(side).await?
            };
            let fold = fold_breakdown(&days, PREVIOUS_FOLD_CAP, search);
            (Some(fold), Some(comparison_echo(&p)), None, false)
        }
    };

    let breakdown = if compare_error.is_some() {
        assemble_breakdown(
            dimension,
            limit,
            &current_fold,
            None,
            CompareMode::None,
            false,
            req.matches_project_timezone,
            unavailable,
            false,
        )
    } else {
        assemble_breakdown(
            dimension,
            limit,
            &current_fold,
            prev_fold.as_ref(),
            req.compare,
            incomplete_baseline,
            req.matches_project_timezone,
            unavailable,
            prev_unavailable,
        )
    };

    let mut data = json!({ "breakdown": breakdown });
    if !filter.is_empty() {
        data["filters"] = filter.to_json();
    }
    if let Some(c) = comparison_json
        && compare_error.is_none()
        && req.compare == CompareMode::PreviousPeriod
    {
        data["comparison"] = c;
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
