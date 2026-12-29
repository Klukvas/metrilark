//! Report routes of ticket 3-04 (overview, breakdown, dimensions).
//!
//! S6: tenant report queue, SLO `report_class` metrics, CH-unavailable hooks.

mod breakdown;
mod breakdown_goal;
mod breakdown_sides;
mod context;
mod duration;
mod envelope;
mod estimate;
mod estimate_overview;
mod export_source;
mod filtered_overview;
mod funnel;
mod goal_cells;
mod goals;
mod overview;
mod overview_frame;
mod overview_previous;
mod params;
mod population_reads;
mod portfolio;
mod portfolio_reads;
mod queue;
mod realtime;
mod refusals;
mod routes;
mod series_gaps;
mod series_reads;
mod side_totals;
mod staging_floor;
mod timeseries;

#[cfg(all(test, feature = "test-hooks"))]
mod http_tests;
#[cfg(all(test, feature = "test-hooks"))]
mod isolation_tests;

use context::{
    ZoneColumns, report_days, report_environment, timezone_history_from_ctx, timezone_history_of,
    to_query_facts,
};
use duration::DurationGuard;
use envelope::base_envelope;
pub use export_source::ExportReports;
use params::{ReportParams, require_environment};
pub use queue::{REPORT_DURATION, ReportQueue};
pub(crate) use refusals::{first_disallowed_filter, reject_to_api};
use refusals::{refuse_disallowed_dimension, refuse_disallowed_filters};
pub use routes::REPORT_OPERATIONS;
pub(crate) use staging_floor::staging_raw_floor;

use crate::{
    authz::{self, Scope},
    bearer::Caller,
    error::ApiError,
    http::App,
};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_query::{RegistryDimensionKey, list_dimensions};
use serde_json::json;
use std::collections::BTreeSet;

/// Mounted report operations that read ClickHouse, so answer 503 without
/// it and under a restore pause: every report operation except
/// [`NO_CLICKHOUSE_OPERATIONS`]. All of 3-10 is mounted since S7.
#[cfg_attr(not(test), allow(dead_code))] // exercised by the S6-6/S8 tests
pub fn ch_unavailable_query_ops() -> &'static [&'static str] {
    &[
        "getOverviewReport",
        "getBreakdownReport",
        "getGoalsReport",
        "getFunnelReport",
        "getTimeseriesReport",
        "getRealtimeReport",
        "getRangeEstimate",
        "getPortfolioReport",
    ]
}

pub fn is_operation(name: &str) -> bool {
    matches!(
        name,
        "listDimensions"
            | "getOverviewReport"
            | "getBreakdownReport"
            | "approvePropertyKey"
            | "denyPropertyKey"
            | "getGoalsReport"
            | "getFunnelReport"
            | "getTimeseriesReport"
            | "getRangeEstimate"
            | "getRealtimeReport"
            | "getPortfolioReport"
    )
}

/// Report operations that never read ClickHouse: the registry and its
/// decisions. Every other report operation reads it and so answers 503
/// `reports_restoring` under a restore pause (S6-6): `report_context`
/// checks the pause, and each of them starts there.
#[cfg_attr(not(test), allow(dead_code))] // the S6-6 coverage tests
pub(crate) const NO_CLICKHOUSE_OPERATIONS: [&str; 3] =
    ["listDimensions", "approvePropertyKey", "denyPropertyKey"];
pub async fn run(
    app: &App,
    name: &str,
    caller: Caller<'_>,
    path: &str,
    query: &str,
) -> Result<Response, ApiError> {
    let rule = authz::rule(name)?;
    let scope = Scope::parse(path);
    let org = authz::admit(&app.tenancy, rule, caller, scope).await?.0;
    if name == "getPortfolioReport" {
        let call = portfolio::PortfolioCall {
            app,
            repository: &app.auth.projects(),
            caller,
            rule,
            org,
        };
        return portfolio::portfolio_report(&call, &ReportParams::parse(query)?).await;
    }
    let segments: Vec<_> = path.split('/').collect();
    let project = segments
        .get(6)
        .and_then(|p| crate::dto::parse_id("prj", p))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))?;

    let repository = app.auth.projects();
    let property_key = if matches!(name, "approvePropertyKey" | "denyPropertyKey") {
        let raw = segments
            .get(8)
            .copied()
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))?;
        let key = params::decode_path_segment(raw)
            .filter(|key| metrilark_control::property_key::property_key_ok(key))
            .ok_or_else(|| ApiError::field("path.property_key", "invalid_format"))?;
        Some(key)
    } else {
        None
    };

    match name {
        "approvePropertyKey" => {
            let key = property_key.as_deref().expect("parsed");
            let view = repository
                .approve_property_key(&caller.session()?.digest, rule, org, project, key)
                .await
                .map_err(ApiError::from)?;
            return Ok(Json(crate::projects::views::settings(&view)).into_response());
        }
        "denyPropertyKey" => {
            let key = property_key.as_deref().expect("parsed");
            let view = repository
                .deny_property_key(&caller.session()?.digest, rule, org, project, key)
                .await
                .map_err(ApiError::from)?;
            return Ok(Json(crate::projects::views::settings(&view)).into_response());
        }
        _ => {}
    }

    let view = repository
        .get_project(caller.reader(), rule, org, project)
        .await
        .map_err(ApiError::from)?;

    let params = ReportParams::parse(query)?;
    if name == "getRealtimeReport" {
        let request = realtime::RealtimeRequest {
            app,
            repository: &repository,
            caller,
            rule,
            org,
            project,
        };
        return realtime::realtime_report(&request, &params).await;
    }
    if name == "getFunnelReport" {
        return funnel::funnel_report(
            app,
            &repository,
            caller,
            rule,
            org,
            project,
            &view,
            &segments,
            &params,
        )
        .await;
    }
    if name == "getTimeseriesReport" {
        return timeseries::timeseries_report(
            app,
            &repository,
            caller.reader(),
            rule,
            org,
            caller.user_id(),
            project,
            &view,
            &params,
        )
        .await
        .map(answer);
    }
    if name == "getRangeEstimate" {
        let scope = estimate::EstimateScope {
            app,
            repository: &repository,
            session: caller.session()?,
            rule,
            org,
            project,
            view: &view,
        };
        return estimate::range_estimate_report(&scope, &params).await;
    }
    if name == "getGoalsReport" {
        return goals::goals_report(
            app,
            &repository,
            caller.reader(),
            rule,
            org,
            caller.user_id(),
            project,
            &view,
            &params,
        )
        .await
        .map(answer);
    }
    match name {
        "listDimensions" => {
            require_environment(params.environment.as_deref())?;
            let hidden = repository
                .hidden_property_keys(caller.reader(), rule, org, project)
                .await
                .map_err(ApiError::from)?;
            let registry = repository
                .registry_dimension_keys(caller.reader(), rule, org, project)
                .await
                .map_err(ApiError::from)?;
            let hidden_set: BTreeSet<&str> = hidden.iter().map(String::as_str).collect();
            let keys: Vec<RegistryDimensionKey> = registry
                .into_iter()
                .map(|r| RegistryDimensionKey {
                    key: r.key,
                    status: r.status,
                    probable_identifier: r.probable_identifier,
                })
                .collect();
            let items = list_dimensions(&keys, &hidden_set);
            Ok(Json(json!({ "items": items })).into_response())
        }
        "getOverviewReport" | "getBreakdownReport" => {
            let decoded = if name == "getBreakdownReport" {
                let dimension = segments
                    .get(9)
                    .and_then(|raw| params::decode_path_segment(raw))
                    .filter(|dimension| metrilark_query::scope_of(dimension).is_some())
                    .ok_or_else(|| ApiError::field("path.dimension", "invalid_format"))?;
                Some(dimension)
            } else {
                None
            };
            let dimension = decoded.as_deref();
            let (frame, goal) = overview_frame::admit_overview(
                app,
                &repository,
                caller.reader(),
                rule,
                org,
                caller.user_id(),
                project,
                &view,
                dimension,
                &params,
            )
            .await?;
            match (dimension, goal) {
                (Some(dimension), Some(spec)) => {
                    breakdown_goal::breakdown_goal_report(frame, dimension, &spec).await
                }
                (Some(dimension), None) => breakdown::breakdown_report(frame, dimension).await,
                (None, goal) => overview::overview_report(frame, goal).await,
            }
            .map(answer)
        }
        _ => Err(ApiError::new(StatusCode::NOT_FOUND, "not_found")),
    }
}

/// A report envelope as the HTTP answer; an export job takes the envelope.
fn answer(envelope: serde_json::Value) -> Response {
    Json(envelope).into_response()
}

#[cfg(test)]
mod ch_unavailable_hooks {
    use super::{NO_CLICKHOUSE_OPERATIONS, REPORT_OPERATIONS, ch_unavailable_query_ops};
    use std::collections::BTreeSet;

    /// S6-6: a report operation either reads ClickHouse (then it answers
    /// 503 without it and under a restore pause) or is listed as not.
    #[test]
    fn every_report_operation_reads_clickhouse_or_is_exempt() {
        let reading = ch_unavailable_query_ops();
        for operation in REPORT_OPERATIONS {
            let exempt = NO_CLICKHOUSE_OPERATIONS.contains(&operation.name);
            assert_ne!(
                exempt,
                reading.contains(&operation.name),
                "{}: exactly one of reads-ClickHouse and exempt",
                operation.name
            );
        }
    }

    /// S8: the list is exactly the mounted report operations that read
    /// ClickHouse — no hook of an unmounted route, no name twice.
    #[test]
    fn the_list_is_the_mounted_clickhouse_reports_without_duplicates() {
        let listed = ch_unavailable_query_ops();
        let unique: BTreeSet<&str> = listed.iter().copied().collect();
        assert_eq!(unique.len(), listed.len(), "a name listed twice");
        let mounted: BTreeSet<&str> = REPORT_OPERATIONS
            .iter()
            .map(|operation| operation.name)
            .filter(|name| !NO_CLICKHOUSE_OPERATIONS.contains(name))
            .collect();
        assert_eq!(unique, mounted);
        for name in [
            "getTimeseriesReport",
            "getRealtimeReport",
            "getRangeEstimate",
            "getPortfolioReport",
        ] {
            assert!(unique.contains(name), "3-10 operation missing: {name}");
        }
    }
}
