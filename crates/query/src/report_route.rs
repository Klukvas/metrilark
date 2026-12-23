//! The route of a report's past days (ADR-0006 §7): one decision shared by
//! the report handlers and `getRangeEstimate` (консилиум 3-10 Q4), so the
//! estimate never disagrees with the report it estimates.
//!
//! `raw_path` is the estimate's `route = raw`: the report reads raw for
//! past days of its main period by form, so `raw_not_retained` and the raw
//! row budget apply. Today, dirty days and a paired `until` read raw too,
//! but they change neither the route nor the limits (ADR-0006 §7).

use crate::budget::{check_raw_budget, reject_raw_not_retained};
use crate::compare::CompareMode;
use crate::error::ReportReject;
use crate::period::{Period, check_agg_floor};
use crate::request::ReportRequest;
use crate::routing::{DayFacts, DaySourceRule, estimated_all_days_raw_rows, plan_period};
use crate::slo::{
    ReportClass, filters_require_raw, foreign_breakdown, form_requires_past_raw, report_class,
};
use crate::timeseries::{SeriesInterval, SeriesRoute};
use chrono::NaiveDate;
use std::collections::BTreeMap;

/// The report whose route is decided (`getRangeEstimate` `report`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteReport {
    Overview,
    Breakdown,
    Goals,
    Funnel,
    Timeseries,
}

impl RouteReport {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "overview" => Some(Self::Overview),
            "breakdown" => Some(Self::Breakdown),
            "goals" => Some(Self::Goals),
            "funnel" => Some(Self::Funnel),
            "timeseries" => Some(Self::Timeseries),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Breakdown => "breakdown",
            Self::Goals => "goals",
            Self::Funnel => "funnel",
            Self::Timeseries => "timeseries",
        }
    }
}

/// Route and limits of one report request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReportRoute {
    /// Past days of the main period read raw by form (`route = raw`).
    pub raw_path: bool,
    /// `report_class` raw: `raw_path`, or a form that reads some past day
    /// raw without changing the route (a breakdown's paired `until`).
    pub class_raw: bool,
    /// The raw budget over every day of the main period, checked by the
    /// handler once the markers are read ([`Self::check_raw_limits`]).
    pub budget_period: bool,
    /// The raw budget over every day of both sides, checked by the
    /// report's own planner (`SeriesSetup::plan`, `plan_goal_previous`)
    /// once the previous side is known.
    pub budget_both_sides: bool,
}

impl ReportRoute {
    fn new(raw_path: bool, class_raw: bool, budget_period: bool, budget_both_sides: bool) -> Self {
        Self {
            raw_path,
            class_raw: class_raw || raw_path,
            budget_period: raw_path && budget_period,
            budget_both_sides: raw_path && budget_both_sides,
        }
    }

    /// `history_not_retained`, then `raw_not_retained` of a raw-path period
    /// wholly before `raw_floor_date` — known from the control plane alone,
    /// before any ClickHouse read. A period that only starts before the
    /// floor is refused by [`Self::check_raw_limits`], once the markers give
    /// its `allowed_period` the row budget (3-10 S10b, S5-2).
    pub fn check_floors(
        &self,
        period: Period,
        agg_floor: Option<NaiveDate>,
        raw_floor: Option<NaiveDate>,
    ) -> Result<(), ReportReject> {
        check_agg_floor(period, agg_floor)?;
        match raw_floor {
            Some(floor) if self.raw_path && period.to < floor => {
                Err(reject_raw_not_retained(period, floor, 0))
            }
            _ => Ok(()),
        }
    }

    /// `raw_not_retained` with `allowed_period` clipped to `raw_floor_date`
    /// and then to the row budget of the clipped days (`ErrorDetails`), then
    /// the raw budget over every day of the main period — once its markers
    /// are read and before the first raw row. `getRangeEstimate` answers by
    /// the same call.
    pub fn check_raw_limits(
        &self,
        period: Period,
        raw_floor: Option<NaiveDate>,
        facts: &BTreeMap<NaiveDate, DayFacts>,
    ) -> Result<(), ReportReject> {
        if !self.raw_path {
            return Ok(());
        }
        if let Some(floor) = raw_floor
            && period.from < floor
        {
            let rows_from_floor = if floor <= period.to {
                let clipped = Period {
                    from: floor,
                    to: period.to,
                };
                estimated_all_days_raw_rows(&plan_period(clipped, raw_floor, facts), facts)
            } else {
                0
            };
            return Err(reject_raw_not_retained(period, floor, rows_from_floor));
        }
        if self.budget_period {
            let plan = plan_period(period, raw_floor, facts);
            check_raw_budget(period, estimated_all_days_raw_rows(&plan, facts))?;
        }
        Ok(())
    }

    /// `report_class` of the request; `paired_raw` — a series' paired
    /// «today» read raw up to `until`.
    pub fn class(&self, period: Period, paired_raw: bool) -> ReportClass {
        report_class(period, self.class_raw || paired_raw)
    }
}

/// Overview or breakdown: the route and the day sources of its reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverviewRoute {
    pub read_plan: ReportRoute,
    /// KPI days (the conversion denominator with a goal).
    pub sources: DaySourceRule,
    /// Goal cells, with `goal_id`.
    pub goal_sources: Option<DaySourceRule>,
}

/// `getOverviewReport` / `getBreakdownReport`.
pub fn overview_route(
    req: &ReportRequest,
    filters: &[String],
    breakdown: bool,
    goal: bool,
) -> OverviewRoute {
    // A filter that is not an overview's in the project timezone reads every
    // day raw (3-10 S9-1): no aggregate holds a filtered breakdown, goal cell
    // or 15-minute bucket.
    let filter_raw = !filters.is_empty() && (breakdown || goal || !req.matches_project_timezone);
    let past_raw = filter_raw
        || form_requires_past_raw(
            filters,
            breakdown,
            req.compare,
            req.period,
            req.report_tz,
            req.now,
            req.matches_project_timezone,
        );
    // With a goal in the project timezone the KPI fold reads each day from
    // the same source as the goal cells (getGoalsReport rule); in a foreign
    // timezone the KPI does not change with goal_id and the goal cells are
    // raw by report dates.
    let filtered_raw = filter_raw || filters_require_raw(filters);
    let sources = if filtered_raw {
        DaySourceRule {
            force_raw: true,
            partial_aggregates_need_raw: true,
        }
    } else {
        DaySourceRule::overview(goal, req.matches_project_timezone, past_raw)
    };
    let goal_sources =
        goal.then(|| DaySourceRule::goal_cells(req.matches_project_timezone, past_raw));
    let goal_raw = goal_sources.is_some_and(|rule| rule.force_raw);
    // BreakdownRow with goal_id: every day raw over both sides (консилиум
    // 3-10 Q3).
    let breakdown_goal = breakdown && goal;
    // A filter beyond aggregates (3-10 S9-1) and a foreign-timezone
    // breakdown read raw for past days by form (ADR-0006 §7), so the raw
    // limits apply.
    let form_raw = filtered_raw || foreign_breakdown(breakdown, req.matches_project_timezone);
    OverviewRoute {
        read_plan: ReportRoute::new(
            sources.force_raw || goal_raw || breakdown_goal || form_raw,
            past_raw,
            goal_raw || form_raw,
            breakdown_goal,
        ),
        sources,
        goal_sources,
    }
}

/// `getGoalsReport`: the route and the day sources of its reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoalsRoute {
    pub read_plan: ReportRoute,
    /// The visitors denominator.
    pub sources: DaySourceRule,
    /// The goal cells, raw by report dates in a foreign timezone.
    pub cell_sources: DaySourceRule,
}

/// `getGoalsReport`: goals without filters → aggregates; goal + filter → raw.
pub fn goals_route(req: &ReportRequest, filters: &[String]) -> GoalsRoute {
    let past_raw = !filters.is_empty()
        || form_requires_past_raw(
            filters,
            false,
            req.compare,
            req.period,
            req.report_tz,
            req.now,
            req.matches_project_timezone,
        );
    let cell_sources = DaySourceRule::goal_cells(req.matches_project_timezone, past_raw);
    GoalsRoute {
        read_plan: ReportRoute::new(cell_sources.force_raw, false, true, false),
        sources: DaySourceRule::goals(past_raw),
        cell_sources,
    }
}

/// `getFunnelReport` reads raw for every non-empty day (ADR-0006 §7).
pub fn funnel_route() -> ReportRoute {
    ReportRoute::new(true, true, true, false)
}

/// `getTimeseriesReport`: the route and the series form of its reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeseriesRoute {
    pub read_plan: ReportRoute,
    pub series: SeriesRoute,
}

/// `getTimeseriesReport`: filters that need past raw read every day raw
/// (ADR-0006 §7), and so do an hourly series with any filter, hourly
/// visitors and hourly goals (консилиум 3-10 Q1).
pub fn timeseries_route(
    req: &ReportRequest,
    filters: &[String],
    metric: &'static str,
    interval: SeriesInterval,
    goal: bool,
) -> TimeseriesRoute {
    // A filtered series reads every day raw (3-10 S9-1).
    let force_raw = !filters.is_empty()
        || form_requires_past_raw(
            filters,
            false,
            CompareMode::None,
            req.period,
            req.report_tz,
            req.now,
            req.matches_project_timezone,
        );
    let series = SeriesRoute {
        metric,
        interval,
        has_goal: goal,
        matches_project_timezone: req.matches_project_timezone,
        force_raw,
    };
    TimeseriesRoute {
        read_plan: ReportRoute::new(series.raw_path(), false, false, true),
        series,
    }
}

/// What a request asks of a report, for [`report_route`].
#[derive(Debug, Clone, Copy)]
pub struct RouteForm<'a> {
    pub report: RouteReport,
    pub req: &'a ReportRequest,
    pub filters: &'a [String],
    pub goal: bool,
    /// `report = timeseries`: metric and interval.
    pub series: Option<(&'static str, SeriesInterval)>,
}

/// The route of any report — the very function its handler uses.
pub fn report_route(form: &RouteForm<'_>) -> ReportRoute {
    match (form.report, form.series) {
        (RouteReport::Overview, _) => {
            overview_route(form.req, form.filters, false, form.goal).read_plan
        }
        (RouteReport::Breakdown, _) => {
            overview_route(form.req, form.filters, true, form.goal).read_plan
        }
        (RouteReport::Goals, _) => goals_route(form.req, form.filters).read_plan,
        (RouteReport::Funnel, _) => funnel_route(),
        (RouteReport::Timeseries, Some((metric, interval))) => {
            timeseries_route(form.req, form.filters, metric, interval, form.goal).read_plan
        }
        // A series without its metric is refused by validation first;
        // a day series without filters is the aggregates route.
        (RouteReport::Timeseries, None) => {
            timeseries_route(
                form.req,
                form.filters,
                "pageviews",
                SeriesInterval::Day,
                form.goal,
            )
            .read_plan
        }
    }
}
