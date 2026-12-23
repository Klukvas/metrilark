//! The two sides of a filtered overview (3-10 S9-1). One exact value in the
//! project timezone reads aggregates: a complete aggregate day is `agg_day`
//! and the value's `agg_dim_daily` cells, every other non-empty day reads
//! raw through the population. The side reads raw whole when a day of it
//! cannot be answered from aggregates (`AggregateFilter::aggregate_day`) or
//! a day it must read raw lies before `raw_floor`. Any other filter reads
//! both sides raw.
//!
//! Both sides are planned before the first raw row (3-10 S4-5): the
//! current side's raw days are budgeted (422 `range_too_large`), then both
//! sides' (`errors[comparison]` `range_too_large`, the previous side unread).

use super::population_reads::{FilteredSide, RawScope, filtered_side, side_days};
use super::reject_to_api;
use crate::error::ApiError;
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::DayTotals;
use metrilark_query::population::{DayCut, population_day_side};
use metrilark_query::timeseries::DayBounds;
use metrilark_query::{
    AggregateFilter, DayFacts, DaySource, DimCellCounters, DimDay, GoalDimKey, PeriodPlan,
    ReportFilter, ReportReject, ReportRequest, SideTotals, check_raw_budget, check_raw_floor,
    comparison_error, comparison_raw_before_floor, estimated_all_days_raw_rows,
};
use metrilark_storage::report_ch::AggDimCell;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const RAW_GONE: &str = "Подробные данные прошлого периода уже удалены сроком хранения.";
const OVER_BUDGET: &str =
    "Прошлый период вместе с текущим не помещается в бюджет чтения подробных данных.";

/// One side of a filtered overview.
#[derive(Clone, Copy)]
pub(super) struct SideInput<'a> {
    pub req: &'a ReportRequest,
    /// The report's day boundaries (`ReportDays`, S10b).
    pub bounds: DayBounds<'a>,
    pub plan: &'a PeriodPlan,
    pub facts: &'a BTreeMap<NaiveDate, DayFacts>,
    pub until: Option<DateTime<Utc>>,
    pub unavailable: bool,
}

/// The previous side of a filtered overview.
pub(super) enum PreviousSide {
    Read(FilteredSide),
    /// The `errors[comparison]` entry instead of the side.
    Refused(Value),
}

/// How a side is read.
enum SideRoute {
    Unavailable,
    /// The complete days' totals from aggregates and the days left to raw.
    Aggregates {
        totals: DayTotals,
        raw_days: Vec<(NaiveDate, DayCut)>,
    },
    Raw,
}

/// Both sides of a filtered overview: `form` when the route reads its one
/// value from aggregates; `previous` when a comparison is asked and not
/// already refused.
#[allow(clippy::too_many_arguments)]
pub(super) async fn filtered_overview_sides(
    scope: RawScope<'_>,
    filter: &ReportFilter,
    form: Option<&AggregateFilter>,
    current: SideInput<'_>,
    previous: Option<SideInput<'_>>,
    raw_floor: Option<NaiveDate>,
    goals: &[GoalDimKey],
) -> Result<(FilteredSide, Option<PreviousSide>), ApiError> {
    let CurrentSide {
        side_route: current_route,
        rows: current_rows,
        verdict,
    } = plan_current_side(scope, form, current, raw_floor).await?;
    verdict.map_err(reject_to_api)?;
    let previous_route = match previous {
        Some(side) => {
            let side_route = plan_side(scope, form, side, raw_floor).await?;
            Some(previous_verdict(
                side_route,
                side,
                current,
                current_rows,
                raw_floor,
            ))
        }
        None => None,
    };
    let current_side = read_side(scope, filter, current_route, current, goals).await?;
    let previous_side = match (previous, previous_route) {
        (Some(side), Some(Ok(side_route))) => Some(PreviousSide::Read(
            read_side(scope, filter, side_route, side, goals).await?,
        )),
        (_, Some(Err(refusal))) => Some(PreviousSide::Refused(refusal)),
        _ => None,
    };
    Ok((current_side, previous_side))
}

/// The current side of a filtered overview, planned before any raw row.
pub(super) struct CurrentSide {
    side_route: SideRoute,
    rows: u64,
    /// The report's 422 for this side, if any: `raw_not_retained` when it
    /// reads raw whole, then the raw budget of the days it reads raw.
    pub(super) verdict: Result<(), ReportReject>,
}

impl CurrentSide {
    /// Whether the side reads raw whole (`getRangeEstimate` `route = raw`).
    pub(super) fn reads_raw(&self) -> bool {
        matches!(self.side_route, SideRoute::Raw)
    }
}

/// Plans the current side and applies the report's limits to it.
/// `getRangeEstimate` answers by the same call (S5-2), so its
/// `limit_reason` is the report's at the same moment.
pub(super) async fn plan_current_side(
    scope: RawScope<'_>,
    form: Option<&AggregateFilter>,
    current: SideInput<'_>,
    raw_floor: Option<NaiveDate>,
) -> Result<CurrentSide, ApiError> {
    let side_route = plan_side(scope, form, current, raw_floor).await?;
    let floor = match side_route {
        SideRoute::Raw => check_raw_floor(current.req.period, raw_floor),
        _ => Ok(()),
    };
    let rows = raw_rows(&side_route, current);
    let verdict = floor.and_then(|()| check_raw_budget(current.req.period, rows));
    Ok(CurrentSide {
        side_route,
        rows,
        verdict,
    })
}

/// The previous side's route, or its comparison refusal: raw before the
/// floor, then the raw budget over both sides.
fn previous_verdict(
    side_route: SideRoute,
    side: SideInput<'_>,
    current: SideInput<'_>,
    current_rows: u64,
    raw_floor: Option<NaiveDate>,
) -> Result<SideRoute, Value> {
    let raw_gone = matches!(side_route, SideRoute::Raw)
        && comparison_raw_before_floor(
            side.plan,
            side.bounds.until_day(side.until),
            raw_floor,
            true,
            true,
        );
    if raw_gone {
        return Err(comparison_error("raw_not_retained", RAW_GONE));
    }
    let rows = current_rows.saturating_add(raw_rows(&side_route, side));
    check_raw_budget(current.req.period, rows)
        .map_err(|_| comparison_error("range_too_large", OVER_BUDGET))?;
    Ok(side_route)
}

/// Plans a side without reading raw: aggregate reads only.
async fn plan_side(
    scope: RawScope<'_>,
    form: Option<&AggregateFilter>,
    side: SideInput<'_>,
    raw_floor: Option<NaiveDate>,
) -> Result<SideRoute, ApiError> {
    if side.unavailable {
        return Ok(SideRoute::Unavailable);
    }
    let Some(form) = form else {
        return Ok(SideRoute::Raw);
    };
    let complete: BTreeSet<NaiveDate> = side
        .plan
        .days
        .iter()
        .filter(|day| matches!(day.source, DaySource::Aggregates { .. }))
        .filter(|day| {
            !side
                .bounds
                .day_cut(day.date, side.until, side.req.now)
                .partial
        })
        .map(|day| day.date)
        .collect();
    let (aggregate_days, raw_days): (Vec<_>, Vec<_>) =
        side_days((side.req, side.bounds), side.plan, side.until)
            .into_iter()
            .partition(|(date, _)| complete.contains(date));
    if raw_floor.is_some_and(|floor| raw_days.iter().any(|(date, _)| *date < floor)) {
        return Ok(SideRoute::Raw);
    }
    let (dims, days) = match (complete.first(), complete.last()) {
        (Some(from), Some(to)) => aggregate_reads(scope, form, *from, *to).await?,
        _ => (BTreeMap::new(), BTreeMap::new()),
    };
    let mut totals = DayTotals::default();
    for (date, _) in &aggregate_days {
        let day = days.get(date).copied().unwrap_or_default();
        let dim = dims.get(date).copied().unwrap_or_default();
        match form.aggregate_day(day, dim) {
            Some(day_totals) => totals = totals.saturating_add(day_totals),
            None => return Ok(SideRoute::Raw),
        }
    }
    Ok(SideRoute::Aggregates { totals, raw_days })
}

/// The `agg_day` events of the days a side reads raw.
fn raw_rows(side_route: &SideRoute, side: SideInput<'_>) -> u64 {
    match side_route {
        SideRoute::Unavailable => 0,
        SideRoute::Raw => estimated_all_days_raw_rows(side.plan, side.facts),
        SideRoute::Aggregates { raw_days, .. } => raw_days
            .iter()
            .filter_map(|(date, _)| side.facts.get(date).and_then(|facts| facts.marker))
            .map(|marker| marker.events)
            .fold(0, u64::saturating_add),
    }
}

async fn read_side(
    scope: RawScope<'_>,
    filter: &ReportFilter,
    side_route: SideRoute,
    side: SideInput<'_>,
    goals: &[GoalDimKey],
) -> Result<FilteredSide, ApiError> {
    let (totals, raw_days) = match side_route {
        SideRoute::Unavailable | SideRoute::Raw => {
            return filtered_side(
                scope,
                filter,
                (side.req, side.bounds),
                side.plan,
                side.until,
                side.unavailable,
                goals,
            )
            .await;
        }
        SideRoute::Aggregates { totals, raw_days } => (totals, raw_days),
    };
    let mut totals = totals;
    for (date, cut) in raw_days {
        totals = totals.saturating_add(raw_day_totals(scope, filter, date, cut).await?);
    }
    Ok(FilteredSide {
        side: SideTotals {
            totals,
            unavailable: false,
        },
        goal_cells: Vec::new(),
    })
}

/// The dimension's day rows folded per day, and `agg_day`.
async fn aggregate_reads(
    scope: RawScope<'_>,
    form: &AggregateFilter,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<(BTreeMap<NaiveDate, DimDay>, BTreeMap<NaiveDate, DayTotals>), ApiError> {
    let unavailable = |_: String| reject_to_api(ReportReject::unavailable());
    let rows = metrilark_storage::report_ch::load_agg_dim(
        scope.client,
        scope.project,
        scope.env_id.id,
        scope.generation,
        from,
        to,
        &form.dimension,
    )
    .await
    .map_err(unavailable)?;
    let by_date = rows.iter().fold(
        BTreeMap::<NaiveDate, Vec<&AggDimCell>>::new(),
        |mut by_date, row| {
            by_date.entry(row.analytic_date).or_default().push(row);
            by_date
        },
    );
    let dims = by_date
        .into_iter()
        .map(|(date, day_rows)| {
            let day_rows = day_rows.into_iter().map(|row| {
                let counters = DimCellCounters {
                    events: row.events,
                    pageviews: row.pageviews,
                    visits: row.visits,
                    visit_pageviews: row.visit_pageviews,
                    bounces: row.bounces,
                    duration_us: row.duration_us,
                    visitor_days: row.visitor_days,
                };
                (row.value.as_str(), row.source_class, counters)
            });
            (date, form.dim_day(day_rows))
        })
        .collect();
    let days = metrilark_storage::report_ch::load_agg_day(
        scope.client,
        scope.project,
        scope.env_id.id,
        scope.generation,
        from,
        to,
    )
    .await
    .map_err(unavailable)?
    .into_iter()
    .collect();
    Ok((dims, days))
}

async fn raw_day_totals(
    scope: RawScope<'_>,
    filter: &ReportFilter,
    date: NaiveDate,
    cut: DayCut,
) -> Result<DayTotals, ApiError> {
    let events = scope.day_events(date).await?;
    let day_filter = filter.clone();
    tokio::task::spawn_blocking(move || population_day_side(&events, cut, &day_filter, &[], date).0)
        .await
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))
}
