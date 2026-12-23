//! ClickHouse reads of one side of a time series (3-10 S1).
//!
//! Aggregate days come from `agg_day` (daily points in the project
//! timezone) or `agg_15m` (hourly points, foreign timezone) in one range
//! query; raw days from `events_raw FINAL` with their cut, folded by F off
//! the async workers.

use super::goal_cells::{goal_dim_cell, report_tz_groups_in};
use super::reject_to_api;
use crate::error::ApiError;
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_ingestion::time::TimezoneHistory;
use metrilark_query::goals::{GoalDimCell, GoalDimKey, GoalSide};
use metrilark_query::timeseries::{
    BuiltSeries, DayFold, DayRead, DayWindow, GoalReadings, ProjectDays, ReadingsShape,
    SeriesGoals, SeriesInterval, SeriesPlan, SeriesSetup, SideKind, SideReadings, date_goal,
    fold_filtered_raw_day, fold_raw_day, goal_readings, report_date_goals,
};
use metrilark_query::{Agg15mBucket, Interval};
use metrilark_query::{GapReason, Period, ReportFilter, ReportReject, ReportRequest};
use metrilark_storage::clickhouse::AnalyticsHttp;
use metrilark_storage::report_ch::ReportEnvironment;
use std::collections::{BTreeMap, BTreeSet};

/// Readings of one side: its values from its day folds, and the goal's
/// counts — from the same folds, or by report dates in a foreign timezone.
pub(super) async fn read_side(
    scope: &SeriesScope<'_>,
    setup: &SeriesSetup<'_>,
    plan: &SeriesPlan,
    kind: SideKind,
    period: Period,
) -> Result<(SideReadings, GoalReadings), ApiError> {
    let Some(side) = plan.side(kind) else {
        return Ok((SideReadings::Days(BTreeMap::new()), GoalReadings::None));
    };
    let windows = plan.fold_windows(kind);
    let goal = setup.fold_goal();
    let folds = load_side(scope, &side.reads, setup.shape(), &windows, goal).await?;
    let goal = match goal {
        // The report-date goal groups carry no dimension to filter by: a
        // filtered side counts its goal from its day folds, by analytic
        // date (S9-4, an approximation in a foreign timezone).
        Some(_) if setup.goal_by_report_dates() && !scope.filter.is_empty() => {
            goal_readings(false, &folds)
        }
        Some(key) if setup.goal_by_report_dates() => {
            load_report_date_goals(scope, setup.req.report_timezone, side.span, period, key).await?
        }
        _ => setup.goal_readings(&folds),
    };
    Ok((setup.readings(plan, kind, folds), goal))
}

/// What a series is built from, owned, so that the build can leave the
/// async workers.
pub(super) struct SeriesInputs {
    pub req: ReportRequest,
    pub history: TimezoneHistory,
    pub floor: Option<(NaiveDate, DateTime<Utc>)>,
    pub metric: &'static str,
    pub interval: SeriesInterval,
    pub first_analytic_date: Option<NaiveDate>,
    pub agg_floor: Option<NaiveDate>,
    pub raw_floor: Option<NaiveDate>,
    pub force_raw: bool,
    pub goal: Option<GoalDimKey>,
}

impl SeriesInputs {
    pub(super) fn setup(&self) -> SeriesSetup<'_> {
        SeriesSetup {
            req: &self.req,
            metric: self.metric,
            interval: self.interval,
            project_days: ProjectDays::new(&self.history, self.floor),
            first_analytic_date: self.first_analytic_date,
            agg_floor: self.agg_floor,
            raw_floor: self.raw_floor,
            force_raw: self.force_raw,
            goal: self.goal.as_ref(),
        }
    }
}

/// Both sides read: the readings and goal counts of the build.
pub(super) struct SeriesReadings {
    pub current: SideReadings,
    pub previous: Option<SideReadings>,
    pub goals: SeriesGoals,
}

/// `SeriesSetup::build` off the async workers.
pub(super) async fn build_series(
    inputs: SeriesInputs,
    plan: SeriesPlan,
    gaps: Vec<(DateTime<Utc>, DateTime<Utc>, GapReason)>,
    readings: SeriesReadings,
    processed_until: DateTime<Utc>,
) -> Result<BuiltSeries, ApiError> {
    tokio::task::spawn_blocking(move || {
        inputs.setup().build(
            &plan,
            &gaps,
            &readings.current,
            readings.previous.as_ref(),
            &readings.goals,
            processed_until,
        )
    })
    .await
    .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))
}

/// Where a series reads: the project's environment and generation.
pub(super) struct SeriesScope<'a> {
    pub client: &'a AnalyticsHttp,
    pub project: uuid::Uuid,
    pub env_id: ReportEnvironment,
    pub generation: u64,
    pub hidden: &'a BTreeSet<&'a str>,
    /// The request's filter; an empty one reads every population.
    pub filter: &'a ReportFilter,
}

fn unavailable(_: String) -> ApiError {
    reject_to_api(ReportReject::unavailable())
}

/// Day folds of a side from its day reads. Aggregate days come from
/// `agg_day` (`Days` readings) or `agg_15m` (bucket readings); raw days
/// are folded by F with the unique visitors of their `windows`.
pub(super) async fn load_side(
    scope: &SeriesScope<'_>,
    reads: &[(NaiveDate, DayRead)],
    shape: ReadingsShape,
    windows: &BTreeMap<NaiveDate, Vec<DayWindow>>,
    goal: Option<&GoalDimKey>,
) -> Result<BTreeMap<NaiveDate, DayFold>, ApiError> {
    let day_totals = shape == ReadingsShape::Days;
    let mut folds = load_aggregate_days(scope, reads, day_totals).await?;
    if let Some(goal) = goal.filter(|_| day_totals) {
        for (date, side) in load_aggregate_goals(scope, reads, goal).await? {
            folds.entry(date).or_default().goal = side;
        }
    }
    for (date, read) in reads {
        if let DayRead::Raw { cut } = read {
            let day_windows = windows.get(date).cloned().unwrap_or_default();
            let fold = load_raw_day(scope, *date, *cut, day_windows, goal.cloned()).await?;
            folds.insert(*date, fold);
        }
    }
    Ok(folds)
}

/// The goal's counts of the aggregate days from `agg_dim_daily` — the
/// source of those days' visitors denominator (3-05 goals rule).
async fn load_aggregate_goals(
    scope: &SeriesScope<'_>,
    reads: &[(NaiveDate, DayRead)],
    goal: &GoalDimKey,
) -> Result<BTreeMap<NaiveDate, GoalSide>, ApiError> {
    let dates: BTreeSet<NaiveDate> = reads
        .iter()
        .filter(|(_, read)| *read == DayRead::Aggregates)
        .map(|(date, _)| *date)
        .collect();
    let (Some(from), Some(to)) = (dates.first().copied(), dates.last().copied()) else {
        return Ok(BTreeMap::new());
    };
    let cells: Vec<GoalDimCell> = metrilark_storage::report_ch::load_agg_dim_goals(
        scope.client,
        scope.project,
        scope.env_id.id,
        scope.generation,
        from,
        to,
        goal.dimension,
    )
    .await
    .map_err(unavailable)?
    .into_iter()
    .map(goal_dim_cell)
    .collect();
    Ok(dates
        .into_iter()
        .map(|date| (date, date_goal(&cells, goal, date)))
        .collect())
}

/// A daily goal series in a foreign timezone: the goal's counts per report
/// date of the side's raw events (3-05 `goal_report_tz.ch.sql`).
async fn load_report_date_goals(
    scope: &SeriesScope<'_>,
    report_timezone: &str,
    span: Interval,
    period: Period,
    goal: &GoalDimKey,
) -> Result<GoalReadings, ApiError> {
    let groups = report_tz_groups_in(
        scope.client,
        scope.project,
        scope.env_id,
        scope.generation,
        report_timezone,
        span,
        period,
    )
    .await?;
    Ok(report_date_goals(&groups, goal))
}

async fn load_aggregate_days(
    scope: &SeriesScope<'_>,
    reads: &[(NaiveDate, DayRead)],
    day_totals: bool,
) -> Result<BTreeMap<NaiveDate, DayFold>, ApiError> {
    let dates: BTreeSet<NaiveDate> = reads
        .iter()
        .filter(|(_, read)| *read == DayRead::Aggregates)
        .map(|(date, _)| *date)
        .collect();
    let (Some(from), Some(to)) = (dates.first().copied(), dates.last().copied()) else {
        return Ok(BTreeMap::new());
    };
    let mut folds: BTreeMap<NaiveDate, DayFold> = BTreeMap::new();
    if day_totals {
        let days = metrilark_storage::report_ch::load_agg_day(
            scope.client,
            scope.project,
            scope.env_id.id,
            scope.generation,
            from,
            to,
        )
        .await
        .map_err(unavailable)?;
        for (date, totals) in days.into_iter().filter(|(d, _)| dates.contains(d)) {
            folds.entry(date).or_default().totals = totals;
        }
        return Ok(folds);
    }
    let buckets = metrilark_storage::report_ch::load_agg_15m(
        scope.client,
        scope.project,
        scope.env_id.id,
        scope.generation,
        from,
        to,
    )
    .await
    .map_err(unavailable)?;
    for bucket in buckets
        .into_iter()
        .filter(|b| dates.contains(&b.analytic_date))
    {
        folds
            .entry(bucket.analytic_date)
            .or_default()
            .buckets
            .push(Agg15mBucket {
                analytic_date: bucket.analytic_date,
                bucket_utc: bucket.bucket_utc,
                totals: bucket.totals,
            });
    }
    Ok(folds)
}

async fn load_raw_day(
    scope: &SeriesScope<'_>,
    date: NaiveDate,
    cut: Option<DateTime<Utc>>,
    windows: Vec<DayWindow>,
    goal: Option<GoalDimKey>,
) -> Result<DayFold, ApiError> {
    let events = metrilark_storage::report_ch::load_raw_events(
        scope.client,
        scope.project,
        scope.env_id,
        scope.generation,
        date,
        scope.hidden,
        cut,
    )
    .await
    .map_err(unavailable)?;
    if !scope.filter.is_empty() {
        let filter = scope.filter.clone();
        return tokio::task::spawn_blocking(move || {
            fold_filtered_raw_day(&events, &windows, goal.as_ref(), &filter)
        })
        .await
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"));
    }
    tokio::task::spawn_blocking(move || fold_raw_day(events, &windows, goal.as_ref()))
        .await
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))
}
