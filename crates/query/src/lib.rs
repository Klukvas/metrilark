//! Reports over ClickHouse aggregates and raw rows (metrics.md).
//!
//! Stage 3-04 S4: overview + breakdown via shared F (`metrilark-metrics`) + aggregates.

pub mod breakdown;
pub mod breakdown_goal;
pub mod budget;
pub mod clock;
pub mod collect;
pub mod compare;
pub mod comparison;
pub mod diagnostics;
pub mod dimensions;
pub mod error;
pub mod estimate;
pub mod export;
pub mod filter;
pub mod filter_aggregate;
pub mod freshness;
pub mod funnel;
pub mod gaps;
pub mod goal_rows;
pub mod goals;
pub mod keys;
pub mod overview;
pub mod period;
pub mod population;
pub mod portfolio;
pub mod realtime;
pub mod report_days;
pub mod report_route;
pub mod report_tz_goals;
pub mod request;
pub mod routing;
pub mod slo;
pub mod sql;
pub mod staging_floor;
pub mod timeseries;
pub mod timezone;
pub mod values;

#[cfg(test)]
mod golden_breakdown_goal;
#[cfg(test)]
mod golden_engagement;
#[cfg(test)]
mod golden_filters;
#[cfg(test)]
mod golden_funnel;
#[cfg(test)]
mod golden_goals;
#[cfg(test)]
mod golden_harness;
#[cfg(test)]
mod golden_inputs;
#[cfg(test)]
mod golden_portfolio;
#[cfg(test)]
mod golden_range_estimate;
#[cfg(test)]
mod golden_realtime;
#[cfg(test)]
mod golden_timeseries;
#[cfg(test)]
mod realtime_tests;
#[cfg(test)]
mod report_days_tests;
#[cfg(test)]
mod report_route_tests;

pub use breakdown::{
    BreakdownFold, DayDimRows, DimTotals, OTHER_VALUE, apply_day_identity, assemble_breakdown,
    cmp_dim_keys, fold_breakdown, other_nulls_visit_metrics,
};
pub use budget::{
    MAX_ROWS_TO_READ, RAW_BUDGET_ROWS, RAW_FINAL_SETTINGS, check_floors_and_budget,
    check_raw_budget, reject_raw_not_retained,
};
pub use clock::{now, report_instant};
pub use collect::{Agg15mBucket, fold_buckets};
pub use compare::{CompareMode, PreviousPeriod, previous_period, previous_period_by};
pub use comparison::{
    actual_interval, comparison_echo, comparison_error, comparison_interval, period_dates,
};
pub use diagnostics::{
    ActiveCheck, DiagnosticsState, FLUSH_LIMIT, LAG_LIMIT, LastCheck, QUIET_LIMIT, READ_LIMIT_MS,
    SdkSeenRow, assemble as assemble_diagnostics, dominant_reject_code, expected_next_steps,
    expected_status, filter_privacy_keys, map_token_outcome, outcome_flush_stale, waits_processing,
};
pub use dimensions::{
    DimensionInfo, DimensionScope, RegistryDimensionKey, builtin_dimensions, list_dimensions,
    prop_key_filter_allowed, prop_key_from_filter, scope_of,
};
pub use error::ReportReject;
pub use estimate::{EstimateInputs, estimate_limits, range_estimate, series_limits};
pub use filter::{AppliedFilter, FilterOp, InvalidFilter, ReportFilter};
pub use filter_aggregate::{AggregateFilter, DimCellCounters, DimDay};
pub use freshness::{Freshness, freshness, freshness_with_history};
pub use funnel::{FunnelCounts, assemble_funnel, compute_funnel_counts, parse_funnel_steps};
pub use gaps::{
    DataGap, GapReason, Interval, covers, data_gaps_json, interval_unavailable, merge_gaps,
    select_for_report,
};
pub use goal_rows::{
    GoalSpec, GoalsBaseline, GoalsPeriodSide, assemble_goals_data, goals_baseline,
    overview_metrics_with_goal,
};
pub use goals::{
    GoalDimCell, GoalDimKey, GoalSide, VisitorsSide, assemble_goal_row, fold_goal_side,
    goal_dim_key,
};
pub use keys::HiddenPropertyKeys;
pub use overview::{
    ChangeReason, NullReason, SideTotals, assemble_metrics, comparison_side, period_incomplete,
    sum_days,
};
pub use period::{
    Period, check_agg_floor, check_raw_floor, day_end_exclusive_utc, day_start_utc, validate_period,
};
pub use report_days::ReportDays;
pub use report_route::{
    GoalsRoute, OverviewRoute, ReportRoute, RouteForm, RouteReport, TimeseriesRoute, funnel_route,
    goals_route, overview_route, report_route, timeseries_route,
};
pub use report_tz_goals::{ReportDayEvents, report_tz_analytic_dates, report_tz_goal_cells};
pub use request::{ReportQuery, ReportRequest, validate_report_query};
pub use routing::{
    AggDayMarker, CURRENT_METRICS_V, DayFacts, DayPlan, DaySource, DaySourceRule, MatchingDayCut,
    PeriodPlan, SourceCursor, comparison_raw_before_floor, day_needs_raw,
    estimated_all_days_raw_rows, estimated_raw_rows, matching_day_cut, matching_day_source,
    plan_period, route_day,
};
pub use slo::{ReportClass, form_requires_past_raw, report_class};
pub use staging_floor::{
    FloorObservation, StagingFloorFacts, staging_floor, staging_report_raw_floor,
};
pub use timezone::{resolve_report_timezone, timezone_matches_project};
pub use values::{round_change, round_ratio};

#[cfg(feature = "test-hooks")]
pub use budget::set_raw_budget_rows;
#[cfg(feature = "test-hooks")]
pub use clock::set_clock;
