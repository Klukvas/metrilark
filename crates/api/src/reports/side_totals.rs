//! KPI totals of one period side, read as a series reads its days
//! (`side_reads`): an aggregate day whole from `agg_day` (`agg_15m` in a
//! foreign timezone), a raw day and a partial day — today before `now`, the
//! paired day before `until` — from `events_raw FINAL` with `accepted_at <
//! cut` through F (metrics.md «Сравнение периодов»: visitors and visits
//! count the very events before the cut). In the project timezone the days
//! are the analytic days of the timezone history; in a foreign one the
//! side is summed from the 15-minute buckets of its actual interval.

use super::series_reads::{SeriesScope, load_side};
use super::{reject_to_api, to_query_facts};
use crate::error::ApiError;
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::DayTotals;
use metrilark_query::timeseries::{DayFold, DayRead, ReadingsShape, reads_raw_before, side_reads};
use metrilark_query::{
    GapReason, Interval, Period, PeriodPlan, PreviousPeriod, ReportDays, ReportReject,
    ReportRequest, SideTotals, comparison_error, fold_buckets, interval_unavailable, plan_period,
    report_tz_analytic_dates, sum_days,
};
use serde_json::Value;
use std::collections::BTreeMap;

/// One side of a KPI read: its day plan (the analytic dates that can hold
/// an instant of it) and its actual interval.
pub(super) struct KpiSide<'a> {
    pub(super) plan: &'a PeriodPlan,
    pub(super) span: Interval,
    /// The actual interval lies wholly in data gaps: nothing is read.
    pub(super) unavailable: bool,
    /// Every non-empty day reads raw (a form that needs past raw).
    pub(super) force_raw: bool,
}

/// Analytic dates a side of `period` reads: the period itself in the
/// project timezone, with the slack of two zones' offsets elsewhere.
pub(super) fn side_dates(days: &ReportDays, period: Period) -> Period {
    if days.is_foreign() {
        report_tz_analytic_dates(period)
    } else {
        period
    }
}

/// The plan of a side's read dates from day facts loaded over them.
pub(super) fn side_plan(
    days: &ReportDays,
    period: Period,
    raw_floor: Option<NaiveDate>,
    facts: &BTreeMap<NaiveDate, metrilark_query::DayFacts>,
) -> PeriodPlan {
    plan_period(side_dates(days, period), raw_floor, facts)
}

/// How each analytic day of a side is read.
fn kpi_reads(days: &ReportDays, side: &KpiSide<'_>) -> Result<Vec<(NaiveDate, DayRead)>, ApiError> {
    side_reads(
        side.plan,
        days.project_days(),
        side.span,
        side.force_raw,
        days.is_foreign(),
    )
    .ok_or_else(internal)
}

fn internal() -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
}

pub(super) async fn load_side_totals(
    scope: &SeriesScope<'_>,
    days: &ReportDays,
    side: KpiSide<'_>,
) -> Result<SideTotals, ApiError> {
    if side.unavailable {
        return Ok(SideTotals {
            totals: DayTotals::default(),
            unavailable: true,
        });
    }
    let foreign = days.is_foreign();
    let reads = kpi_reads(days, &side)?;
    let shape = if foreign {
        ReadingsShape::Buckets
    } else {
        ReadingsShape::Days
    };
    let folds = load_side(scope, &reads, shape, &BTreeMap::new(), None).await?;
    Ok(SideTotals {
        totals: side_totals(folds, foreign, side.span),
        unavailable: false,
    })
}

fn side_totals(folds: BTreeMap<NaiveDate, DayFold>, foreign: bool, span: Interval) -> DayTotals {
    if foreign {
        let buckets: Vec<_> = folds.into_values().flat_map(|fold| fold.buckets).collect();
        return fold_buckets(&buckets, span);
    }
    sum_days(folds.into_values().map(|fold| fold.totals))
}

/// The previous side of a KPI: what it is read from and what it gave.
pub(super) struct PreviousKpi {
    /// The previous period's own days (the goal cells read them); without
    /// markers when the side is refused before any read.
    pub(super) plan: PeriodPlan,
    /// `None` when the comparison is refused.
    pub(super) totals: Option<SideTotals>,
    /// The comparison block of `errors[]`.
    pub(super) error: Option<Value>,
}

/// What the previous side of a KPI needs besides ClickHouse.
pub(super) struct PreviousInputs<'a> {
    pub(super) req: &'a ReportRequest,
    pub(super) previous: &'a PreviousPeriod,
    pub(super) agg_floor: Option<NaiveDate>,
    pub(super) raw_floor: Option<NaiveDate>,
    pub(super) merged: &'a [(DateTime<Utc>, DateTime<Utc>, GapReason)],
    pub(super) force_raw: bool,
    pub(super) checkpoint_stream: &'a str,
}

/// The previous side of `compare=previous_period`: its comparison block,
/// then its totals. `history_not_retained` (aggregates gone, or a paired
/// «today» before the timezone floor) is known from the control plane, so
/// the side is not read at all; otherwise its day markers are read and
/// `raw_not_retained` refuses it when a day it reads raw — the paired day
/// cut by `until` included — or one of `also_raw` lies before
/// `raw_floor_date`.
pub(super) async fn load_previous_kpi(
    scope: &SeriesScope<'_>,
    days: &ReportDays,
    inputs: PreviousInputs<'_>,
    also_raw: impl FnOnce(&PeriodPlan) -> bool,
) -> Result<PreviousKpi, ApiError> {
    let PreviousInputs {
        req,
        previous,
        agg_floor,
        raw_floor,
        merged,
        force_raw,
        checkpoint_stream,
    } = inputs;
    let refusal = days
        .bounds()
        .previous_history_refusal(previous, req.period, req.now, agg_floor);
    if let Some(error) = refusal {
        return Ok(PreviousKpi {
            plan: plan_period(previous.period, raw_floor, &BTreeMap::new()),
            totals: None,
            error: Some(error),
        });
    }
    let dates = side_dates(days, previous.period);
    let (facts, _) = metrilark_storage::report_ch::load_day_facts(
        scope.client,
        scope.project,
        scope.env_id.id,
        scope.generation,
        dates.from,
        dates.to,
        checkpoint_stream,
    )
    .await
    .map_err(|_| reject_to_api(ReportReject::unavailable()))?;
    let facts = to_query_facts(facts);
    let plan = plan_period(previous.period, raw_floor, &facts);
    let read_plan = side_plan(days, previous.period, raw_floor, &facts);
    let span = days
        .bounds()
        .comparison_interval(Some(previous), req.now)
        .ok_or_else(internal)?;
    let side = KpiSide {
        plan: &read_plan,
        span,
        unavailable: interval_unavailable(span, merged),
        force_raw,
    };
    if reads_raw_before(&kpi_reads(days, &side)?, raw_floor) || also_raw(&plan) {
        return Ok(PreviousKpi {
            plan,
            totals: None,
            error: Some(comparison_error(
                "raw_not_retained",
                "Подробные данные прошлого периода уже удалены сроком хранения.",
            )),
        });
    }
    let totals = load_side_totals(scope, days, side).await?;
    Ok(PreviousKpi {
        plan,
        totals: Some(totals),
        error: None,
    })
}
