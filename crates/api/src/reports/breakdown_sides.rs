//! The sides of `getBreakdownReport` without `goal_id`: the previous side
//! planned and refused by its retention floors before a row of either side
//! is read (as overview and goals after S10b review item 3), then the days
//! each side reads — by analytic days in the project timezone, by report
//! dates in a foreign one (S10c). A foreign side reads the analytic days
//! around its period raw, so both sides are budgeted over those days
//! before any raw read (S10c review A).

use super::population_reads::{RawScope, population_dim_day};
use super::side_totals::{side_dates, side_plan};
use super::{reject_to_api, to_query_facts};
use crate::error::ApiError;
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_query::population::DayCut;
use metrilark_query::timeseries::{DayRead, side_reads};
use metrilark_query::{
    CompareMode, DayDimRows, DayFacts, DaySource, DimTotals, Interval, PeriodPlan, PreviousPeriod,
    ReportDays, ReportFilter, ReportReject, ReportRequest, check_raw_budget, comparison_error,
    comparison_raw_before_floor,
};
use metrilark_storage::projects::ProjectReportContext;
use serde_json::Value;
use std::collections::BTreeMap;

/// What a breakdown reads its sides with.
pub(super) struct BreakdownReads<'a> {
    pub scope: RawScope<'a>,
    pub filter: &'a ReportFilter,
    pub dimension: &'a str,
    pub days: &'a ReportDays,
    pub checkpoint_stream: &'a str,
}

/// The previous side of `compare=previous_period`, planned before any row.
pub(super) enum PreviousBreakdown {
    None,
    /// Earlier than the first analytic day: echoed, not read.
    IncompleteBaseline(PreviousPeriod),
    /// The comparison block of `errors[]` instead of the comparison.
    Refused(Value),
    Read {
        previous: PreviousPeriod,
        plan: PeriodPlan,
        /// The actual interval; `None` when a boundary does not exist.
        span: Option<Interval>,
    },
}

const RAW_GONE: &str = "Подробные данные прошлого периода уже удалены сроком хранения.";
const OVER_BUDGET: &str =
    "Прошлый период вместе с текущим не помещается в бюджет чтения подробных данных.";
const NO_INTERVAL: &str = "Границы прошлого периода в этом часовом поясе не определены.";

/// What the previous side is planned against: whether the gaps cover its
/// actual interval (then nothing of it is read) and the raw rows the
/// current side reads.
#[derive(Debug, Clone, Copy)]
pub(super) struct PreviousBudget {
    pub unavailable: bool,
    pub current_rows: u64,
}

/// One side's reads: its request (the side's period), the plan of the
/// analytic days it can read (`side_plan`), `until` and its actual interval
/// (a foreign side is read by it, so there a missing one is a 500).
pub(super) struct SideRead<'a> {
    pub req: &'a ReportRequest,
    pub plan: &'a PeriodPlan,
    pub until: Option<DateTime<Utc>>,
    pub span: Option<Interval>,
}

fn internal() -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
}

impl BreakdownReads<'_> {
    /// The previous side: `history_not_retained` from the control plane
    /// before any read, its day markers included; then `raw_not_retained`
    /// when a day it reads raw — the paired day cut by `until` included,
    /// in a foreign timezone any analytic day it reads — lies before
    /// `raw_floor_date`; in a foreign timezone then `range_too_large` when
    /// both sides' raw days exceed the budget.
    pub(super) async fn plan_previous(
        &self,
        req: &ReportRequest,
        previous: Option<&PreviousPeriod>,
        ctx: &ProjectReportContext,
        budget: PreviousBudget,
    ) -> Result<PreviousBreakdown, ApiError> {
        let p = match (req.compare, previous) {
            (CompareMode::PreviousPeriod, Some(p)) if p.incomplete_baseline => {
                return Ok(PreviousBreakdown::IncompleteBaseline(p.clone()));
            }
            (CompareMode::PreviousPeriod, Some(p)) => p,
            _ => return Ok(PreviousBreakdown::None),
        };
        let bounds = self.days.bounds();
        if let Some(refusal) =
            bounds.previous_history_refusal(p, req.period, req.now, ctx.agg_floor_date)
        {
            return Ok(PreviousBreakdown::Refused(refusal));
        }
        let dates = side_dates(self.days, p.period);
        let (facts, _) = metrilark_storage::report_ch::load_day_facts(
            self.scope.client,
            self.scope.project,
            self.scope.env_id.id,
            self.scope.generation,
            dates.from,
            dates.to,
            self.checkpoint_stream,
        )
        .await
        .map_err(|_| reject_to_api(ReportReject::unavailable()))?;
        let raw_floor = ctx.raw_floor_date;
        let facts = to_query_facts(facts);
        let plan = side_plan(self.days, p.period, raw_floor, &facts);
        let span = bounds.comparison_interval(Some(p), req.now);
        let refusal = if self.days.is_foreign() {
            let side = ForeignPrevious {
                plan: &plan,
                facts: &facts,
                span,
                raw_floor,
            };
            self.foreign_previous_refusal(req, side, budget)?
        } else {
            comparison_raw_before_floor(
                &plan,
                bounds.until_day(p.until),
                raw_floor,
                true,                    // breakdown: partial agg days need raw
                !self.filter.is_empty(), // a filter reads every day raw (S9-1)
            )
            .then(|| comparison_error("raw_not_retained", RAW_GONE))
        };
        if let Some(refusal) = refusal {
            return Ok(PreviousBreakdown::Refused(refusal));
        }
        Ok(PreviousBreakdown::Read {
            previous: p.clone(),
            plan,
            span,
        })
    }

    /// The raw rows a side reads in a foreign timezone (the `agg_day`
    /// events of its analytic days); none in the project timezone, whose
    /// period the route budgets (`check_raw_limits`).
    pub(super) fn foreign_raw_rows(
        &self,
        plan: &PeriodPlan,
        span: Interval,
        facts: &BTreeMap<NaiveDate, DayFacts>,
    ) -> Result<u64, ApiError> {
        if !self.days.is_foreign() {
            return Ok(0);
        }
        Ok(marker_rows(facts, &self.foreign_dates(plan, span)?))
    }

    /// A foreign previous side's refusal: none when the gaps cover it
    /// (nothing is read); an explicit one without an actual interval;
    /// `raw_not_retained` for a day before the floor; `range_too_large`
    /// when it and the current side exceed the raw budget together.
    fn foreign_previous_refusal(
        &self,
        req: &ReportRequest,
        side: ForeignPrevious<'_>,
        budget: PreviousBudget,
    ) -> Result<Option<Value>, ApiError> {
        if budget.unavailable {
            return Ok(None);
        }
        let Some(span) = side.span else {
            tracing::warn!(
                target: "metrilark_api::reports",
                code = "breakdown_comparison_unbounded",
                project_id = %self.scope.project,
                environment_id = %self.scope.env_id.id,
                report_timezone = req.report_timezone,
                "breakdown comparison interval missing; comparison refused"
            );
            return Ok(Some(comparison_error("internal_error", NO_INTERVAL)));
        };
        let dates = self.foreign_dates(side.plan, span)?;
        if side
            .raw_floor
            .is_some_and(|floor| dates.iter().any(|date| *date < floor))
        {
            return Ok(Some(comparison_error("raw_not_retained", RAW_GONE)));
        }
        let rows = budget
            .current_rows
            .saturating_add(marker_rows(side.facts, &dates));
        Ok(check_raw_budget(req.period, rows)
            .err()
            .map(|_| comparison_error("range_too_large", OVER_BUDGET)))
    }

    /// The analytic days a side in a foreign timezone reads: the non-empty
    /// days of its plan that hold an instant of its actual interval.
    fn foreign_dates(&self, plan: &PeriodPlan, span: Interval) -> Result<Vec<NaiveDate>, ApiError> {
        if span.is_empty() {
            return Ok(Vec::new());
        }
        let reads =
            side_reads(plan, self.days.project_days(), span, true, false).ok_or_else(internal)?;
        Ok(reads
            .into_iter()
            .filter(|(_, read)| matches!(read, DayRead::Raw { .. }))
            .map(|(date, _)| date)
            .collect())
    }

    /// A side in a foreign timezone, by report dates (metrics.md «Периоды
    /// и timezone»): every analytic day holding an instant of its actual
    /// interval, read raw through the population and counted over that
    /// interval — events by their own `accepted_at`, a visit where its
    /// first event is — with rows by the whole analytic day's v′. No
    /// aggregate holds a dimension by 15-minute bucket, so the form is raw
    /// (ADR-0006 §7) under the raw budget, as the overview's raw days.
    async fn foreign_side_days(&self, side: SideRead<'_>) -> Result<Vec<DayDimRows>, ApiError> {
        let span = side.span.ok_or_else(internal)?;
        let cut = DayCut::interval(span.start, span.end);
        let mut out = Vec::new();
        for date in self.foreign_dates(side.plan, span)? {
            let (rows, _) =
                population_dim_day(self.scope, self.filter, date, cut, self.dimension, None)
                    .await?;
            out.push(rows);
        }
        Ok(out)
    }

    /// The days of one side. In the project timezone a filtered side reads
    /// every non-empty day raw through the population (3-10 S9); a partial
    /// day keeps the whole day's v′ and tail and counts up to its cut
    /// (metrics.md «Разбивки и дневной хвост», 3-10 B3); other days are
    /// `agg_dim_daily` or F of the raw day.
    pub(super) async fn side_days(&self, side: SideRead<'_>) -> Result<Vec<DayDimRows>, ApiError> {
        if self.days.is_foreign() {
            return self.foreign_side_days(side).await;
        }
        let SideRead {
            req, plan, until, ..
        } = side;
        let (scope, filter, dimension) = (self.scope, self.filter, self.dimension);
        let bounds = self.days.bounds();
        let mut agg_by_day = self.aggregate_days(req, plan).await?;
        let mut out = Vec::with_capacity(plan.days.len());
        for day in &plan.days {
            let day_cut = bounds.day_cut(day.date, until, req.now);
            let through_population = !filter.is_empty() || day_cut.partial;
            match day.source {
                DaySource::Empty => out.push(DayDimRows::default()),
                _ if through_population => {
                    let cut = DayCut::project_day(day_cut.cut);
                    let (rows, _) =
                        population_dim_day(scope, filter, day.date, cut, dimension, None).await?;
                    out.push(rows);
                }
                DaySource::Aggregates { .. } => {
                    out.push(agg_by_day.remove(&day.date).unwrap_or_default());
                }
                _ => {
                    let cells = metrilark_storage::report_ch::load_raw_day_dim(
                        scope.client,
                        scope.project,
                        scope.env_id,
                        scope.generation,
                        day.date,
                        dimension,
                        scope.hidden,
                    )
                    .await
                    .map_err(|_| reject_to_api(ReportReject::unavailable()))?;
                    out.push(cells_to_day_dim(cells));
                }
            }
        }
        Ok(out)
    }

    /// `agg_dim_daily` of a side's frozen days in the project timezone.
    async fn aggregate_days(
        &self,
        req: &ReportRequest,
        plan: &PeriodPlan,
    ) -> Result<BTreeMap<NaiveDate, DayDimRows>, ApiError> {
        let mut agg_by_day: BTreeMap<NaiveDate, DayDimRows> = BTreeMap::new();
        let need_agg = self.filter.is_empty()
            && plan
                .days
                .iter()
                .any(|d| matches!(d.source, DaySource::Aggregates { .. }));
        if !need_agg {
            return Ok(agg_by_day);
        }
        let from = plan.days.first().map(|d| d.date).unwrap_or(req.period.from);
        let to = plan.days.last().map(|d| d.date).unwrap_or(req.period.to);
        let scope = self.scope;
        let cells = metrilark_storage::report_ch::load_agg_dim(
            scope.client,
            scope.project,
            scope.env_id.id,
            scope.generation,
            from,
            to,
            self.dimension,
        )
        .await
        .map_err(|_| reject_to_api(ReportReject::unavailable()))?;
        for cell in cells {
            let totals = dim_totals(&cell);
            agg_by_day
                .entry(cell.analytic_date)
                .or_default()
                .push(cell.value, totals);
        }
        Ok(agg_by_day)
    }
}

/// The previous side of a foreign breakdown, as planned.
#[derive(Clone, Copy)]
struct ForeignPrevious<'a> {
    plan: &'a PeriodPlan,
    facts: &'a BTreeMap<NaiveDate, DayFacts>,
    span: Option<Interval>,
    raw_floor: Option<NaiveDate>,
}

/// The `agg_day` events of `dates` (the raw budget's estimate).
fn marker_rows(facts: &BTreeMap<NaiveDate, DayFacts>, dates: &[NaiveDate]) -> u64 {
    dates
        .iter()
        .filter_map(|date| facts.get(date).and_then(|day| day.marker))
        .map(|marker| marker.events)
        .fold(0, u64::saturating_add)
}

fn cells_to_day_dim(cells: Vec<metrilark_storage::report_ch::AggDimCell>) -> DayDimRows {
    let mut rows = DayDimRows::default();
    for cell in cells {
        let totals = dim_totals(&cell);
        rows.push(cell.value, totals);
    }
    rows
}

/// A stored or F dimension cell as breakdown counters.
fn dim_totals(cell: &metrilark_storage::report_ch::AggDimCell) -> DimTotals {
    DimTotals::of_class(
        cell.source_class,
        DimTotals {
            events: cell.events,
            pageviews: cell.pageviews,
            visits: cell.visits,
            visit_pageviews: cell.visit_pageviews,
            bounces: cell.bounces,
            duration_us: cell.duration_us,
            visitor_days: cell.visitor_days,
            engaged_ms: cell.engaged_ms,
            engaged_pageviews: cell.engaged_pageviews,
            rank_only_events: 0,
        },
    )
}

#[cfg(test)]
#[path = "breakdown_sides_tests.rs"]
mod tests;
