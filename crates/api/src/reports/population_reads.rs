//! Raw days read through the report population (3-10 S9): a filtered side
//! of an overview / goals report, and breakdown days whose rows keep the
//! whole day's v′ under a cut or a filter (metrics.md «Фильтры»,
//! «Разбивки и дневной хвост»).

use super::reject_to_api;
use crate::error::ApiError;
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::{DayTotals, RawEvent};
use metrilark_query::population::{DayCut, population_day_dim, population_day_side};
use metrilark_query::timeseries::DayBounds;
use metrilark_query::{
    DayDimRows, DaySource, GoalDimCell, GoalDimKey, GoalSide, PeriodPlan, ReportFilter,
    ReportReject, ReportRequest, SideTotals, period_dates, report_tz_analytic_dates,
};
use metrilark_storage::clickhouse::AnalyticsHttp;
use metrilark_storage::report_ch::ReportEnvironment;
use std::collections::{BTreeMap, BTreeSet};

/// Where a report's raw days are read from.
#[derive(Clone, Copy)]
pub(super) struct RawScope<'a> {
    pub client: &'a AnalyticsHttp,
    pub project: uuid::Uuid,
    pub env_id: ReportEnvironment,
    pub generation: u64,
    pub hidden: &'a BTreeSet<&'a str>,
}

impl RawScope<'_> {
    /// The whole stored analytic day: rows are v′ of the whole day, so the
    /// cut is applied by the population, not by the read.
    pub(super) async fn day_events(&self, day: NaiveDate) -> Result<Vec<RawEvent>, ApiError> {
        metrilark_storage::report_ch::load_raw_events(
            self.client,
            self.project,
            self.env_id,
            self.generation,
            day,
            self.hidden,
            None,
        )
        .await
        .map_err(|_| reject_to_api(ReportReject::unavailable()))
    }
}

/// The raw days a side reads and the part of each it counts, by the
/// report's day boundaries (`ReportDays`, S10b). In the project timezone:
/// the side's non-empty days, a partial one up to its cut. In a foreign
/// timezone: every analytic day that can carry an instant of the side's
/// actual interval, windowed to it.
pub(super) fn side_days(
    (req, bounds): (&ReportRequest, DayBounds<'_>),
    plan: &PeriodPlan,
    until: Option<DateTime<Utc>>,
) -> Vec<(NaiveDate, DayCut)> {
    if req.matches_project_timezone {
        return plan
            .days
            .iter()
            .filter(|day| !matches!(day.source, DaySource::Empty))
            .map(|day| {
                let cut = bounds.day_cut(day.date, until, req.now).cut;
                (day.date, DayCut::project_day(cut))
            })
            .collect();
    }
    let Some(interval) = bounds
        .actual_interval(req.period, until, req.now)
        .filter(|interval| interval.start < interval.end)
    else {
        return Vec::new();
    };
    period_dates(report_tz_analytic_dates(req.period))
        .into_iter()
        .map(|date| (date, DayCut::interval(interval.start, interval.end)))
        .collect()
}

fn internal(_: tokio::task::JoinError) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
}

/// A filtered side: its KPI totals and the cells of `goals`.
pub(super) struct FilteredSide {
    pub side: SideTotals,
    pub goal_cells: Vec<GoalDimCell>,
}

/// One side of an overview / goals report under `filter`, every day raw.
pub(super) async fn filtered_side(
    scope: RawScope<'_>,
    filter: &ReportFilter,
    (req, bounds): (&ReportRequest, DayBounds<'_>),
    plan: &PeriodPlan,
    until: Option<DateTime<Utc>>,
    unavailable: bool,
    goals: &[GoalDimKey],
) -> Result<FilteredSide, ApiError> {
    if unavailable {
        return Ok(FilteredSide {
            side: SideTotals {
                totals: DayTotals::default(),
                unavailable: true,
            },
            goal_cells: Vec::new(),
        });
    }
    let mut totals = DayTotals::default();
    let mut goal_cells = Vec::new();
    for (date, cut) in side_days((req, bounds), plan, until) {
        let events = scope.day_events(date).await?;
        let day_filter = filter.clone();
        let day_goals = goals.to_vec();
        // Goal cells are period sums: date them inside the side's period.
        let cell_date = date.clamp(req.period.from, req.period.to);
        let (day_totals, cells) = tokio::task::spawn_blocking(move || {
            population_day_side(&events, cut, &day_filter, &day_goals, cell_date)
        })
        .await
        .map_err(internal)?;
        totals = totals.saturating_add(day_totals);
        goal_cells.extend(cells);
    }
    Ok(FilteredSide {
        side: SideTotals {
            totals,
            unavailable: false,
        },
        goal_cells,
    })
}

/// One raw day of a breakdown: rows by the whole day's v′, counted over
/// `cut` under `filter`, with the goal's counts by row when asked.
pub(super) async fn population_dim_day(
    scope: RawScope<'_>,
    filter: &ReportFilter,
    date: NaiveDate,
    cut: DayCut,
    dimension: &str,
    goal: Option<&GoalDimKey>,
) -> Result<(DayDimRows, BTreeMap<String, GoalSide>), ApiError> {
    let events = scope.day_events(date).await?;
    let day_filter = filter.clone();
    let day_dimension = dimension.to_owned();
    let day_goal = goal.cloned();
    tokio::task::spawn_blocking(move || {
        population_day_dim(&events, cut, &day_filter, &day_dimension, day_goal.as_ref())
    })
    .await
    .map_err(internal)
}
