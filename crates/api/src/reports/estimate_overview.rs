//! `getRangeEstimate` of a filtered overview (3-07 S8, D1). The overview
//! picks its side's route by the data (3-10 S9-1): one exact value reads
//! `agg_dim_daily`, and a day the cells cannot answer sends the side raw,
//! where `raw_not_retained` and the raw budget apply. The estimate plans
//! the current side by the overview's own call (`plan_current_side`), so
//! it gives the report's `limit_reason` at the same moment (S5-2).
//!
//! The previous side is not planned: its refusal is the report's
//! `errors[comparison]`, never the report's 422.

use super::estimate::EstimateScope;
use super::filtered_overview::{SideInput, plan_current_side};
use super::population_reads::RawScope;
use super::series_gaps::{GapScope, gap_hull, read_gaps};
use super::timeseries::internal;
use super::{report_days, report_environment};
use crate::error::ApiError;
use chrono::NaiveDate;
use metrilark_query::{
    CompareMode, DayFacts, HiddenPropertyKeys, ReportFilter, ReportReject, ReportRequest,
    interval_unavailable, plan_period,
};
use metrilark_storage::clickhouse::AnalyticsHttp;
use metrilark_storage::projects::ProjectReportContext;
use std::collections::{BTreeMap, BTreeSet};

/// What the overview's current side is planned from.
pub(super) struct FilteredOverview<'a> {
    pub ctx: &'a ProjectReportContext,
    pub req: &'a ReportRequest,
    pub environment: &'a str,
    pub env_id: uuid::Uuid,
    pub client: &'a AnalyticsHttp,
    pub hidden: &'a HiddenPropertyKeys,
    pub facts: &'a BTreeMap<NaiveDate, DayFacts>,
    pub filter: &'a ReportFilter,
    /// `DaySourceRule::force_raw` of the overview route: no aggregate form.
    pub force_raw: bool,
}

/// The current side's verdict, and whether the side reads raw whole.
pub(super) async fn filtered_overview_limits(
    scope: &EstimateScope<'_>,
    overview: FilteredOverview<'_>,
) -> Result<(Result<(), ReportReject>, bool), ApiError> {
    let FilteredOverview {
        ctx,
        req,
        environment,
        env_id,
        client,
        hidden,
        facts,
        filter,
        force_raw,
    } = overview;
    let days = report_days(ctx, req)?;
    let bounds = days.bounds();
    let current_interval = bounds
        .actual_interval(req.period, None, req.now)
        .ok_or_else(internal)?;
    // The overview's own gap read (S10c): around both sides, fail closed
    // on a reason this build cannot read.
    let previous = match req.compare {
        CompareMode::PreviousPeriod => {
            bounds.previous_period(req.period, req.now, ctx.first_analytic_date)
        }
        CompareMode::None => None,
    };
    let gap_scope = GapScope {
        report: "getRangeEstimate",
        org: scope.org,
        project: scope.project,
        environment: env_id,
    };
    let hull = gap_hull(
        current_interval,
        bounds.comparison_interval(previous.as_ref(), req.now),
    );
    let merged = read_gaps(
        scope.repository,
        (&scope.session.digest).into(),
        scope.rule,
        gap_scope,
        hull,
    )
    .await?;
    let plan = plan_period(req.period, ctx.raw_floor_date, facts);
    let hidden_refs: BTreeSet<&str> = hidden.iter().collect();
    let raw_scope = RawScope {
        client,
        project: scope.project,
        env_id: report_environment(env_id, environment)?,
        generation: u64::try_from(ctx.generation).unwrap_or(1),
        hidden: &hidden_refs,
    };
    let current = SideInput {
        req,
        bounds,
        plan: &plan,
        facts,
        until: None,
        unavailable: interval_unavailable(current_interval, &merged),
    };
    let form = filter.aggregate_form().filter(|_| !force_raw);
    let side = plan_current_side(raw_scope, form.as_ref(), current, ctx.raw_floor_date).await?;
    let reads_raw = side.reads_raw();
    Ok((side.verdict, reads_raw))
}
