//! HTTP operation table of the report routes (3-04, 3-05, 3-10).
use crate::http::Operation;
use axum::routing::MethodFilter;

const fn op(name: &'static str, path: &'static str) -> Operation {
    Operation {
        name,
        path,
        method: MethodFilter::GET,
        verb: "GET",
        authenticated: true,
    }
}

const fn post(name: &'static str, path: &'static str) -> Operation {
    Operation {
        name,
        path,
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: true,
    }
}

pub const REPORT_OPERATIONS: &[Operation] = &[
    op(
        "listDimensions",
        "/api/v1/orgs/{org_id}/projects/{project_id}/dimensions",
    ),
    op(
        "getOverviewReport",
        "/api/v1/orgs/{org_id}/projects/{project_id}/reports/overview",
    ),
    op(
        "getBreakdownReport",
        "/api/v1/orgs/{org_id}/projects/{project_id}/reports/breakdown/{dimension}",
    ),
    post(
        "approvePropertyKey",
        "/api/v1/orgs/{org_id}/projects/{project_id}/properties/{property_key}/approve",
    ),
    post(
        "denyPropertyKey",
        "/api/v1/orgs/{org_id}/projects/{project_id}/properties/{property_key}/deny",
    ),
    op(
        "getGoalsReport",
        "/api/v1/orgs/{org_id}/projects/{project_id}/reports/goals",
    ),
    op(
        "getFunnelReport",
        "/api/v1/orgs/{org_id}/projects/{project_id}/reports/funnels/{funnel_id}",
    ),
    op(
        "getTimeseriesReport",
        "/api/v1/orgs/{org_id}/projects/{project_id}/reports/timeseries",
    ),
    op(
        "getRangeEstimate",
        "/api/v1/orgs/{org_id}/projects/{project_id}/reports/range-estimate",
    ),
    op(
        "getRealtimeReport",
        "/api/v1/orgs/{org_id}/projects/{project_id}/reports/realtime",
    ),
    op(
        "getPortfolioReport",
        "/api/v1/orgs/{org_id}/reports/portfolio",
    ),
];
