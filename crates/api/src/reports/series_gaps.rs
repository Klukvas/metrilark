//! The data gaps of a report (3-10 S10c, the realtime rule of S6-8): read
//! around the actual intervals of the sides it reads, widened to a fixed
//! point (`data_gaps_around`), so merging by reason is exact without every
//! gap of the environment; a gap reason this build cannot read refuses the
//! report instead of answering its intervals as available. Series,
//! overview, breakdown, goals and funnel read their gaps here.

use crate::error::ApiError;
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use metrilark_query::timeseries::SeriesPlan;
use metrilark_query::{GapReason, Interval, merge_gaps};
use metrilark_storage::projects::{DataGapRow, PgProjects};

/// One gap: `[from, to)` and why.
pub(super) type Gap = (DateTime<Utc>, DateTime<Utc>, GapReason);

/// Whose report the gaps are read for (the log fields of a refusal).
#[derive(Debug, Clone, Copy)]
pub(super) struct GapScope {
    /// The OpenAPI operation, e.g. `getOverviewReport`.
    pub report: &'static str,
    pub org: uuid::Uuid,
    pub project: uuid::Uuid,
    pub environment: uuid::Uuid,
}

/// The interval whose gaps a report needs: the hull of its current side's
/// actual interval and of its comparison's (points, metrics and
/// `data_gaps` lie in them).
pub(super) fn gap_hull(current: Interval, previous: Option<Interval>) -> Interval {
    previous
        .into_iter()
        .fold(current, |hull, interval| Interval {
            start: hull.start.min(interval.start),
            end: hull.end.max(interval.end),
        })
}

/// A series' hull: its current side and the previous side it reads.
pub(super) fn series_gap_hull(plan: &SeriesPlan) -> Interval {
    gap_hull(
        plan.current.span,
        plan.previous_side().map(|side| side.span),
    )
}

/// The merged gaps around `hull`, read from the control plane; a reason
/// this build does not know fails the report closed.
pub(super) async fn read_gaps(
    repository: &PgProjects,
    reader: metrilark_storage::projects::ReportReader<'_>,
    rule: &metrilark_control::authz::Rule,
    scope: GapScope,
    hull: Interval,
) -> Result<Vec<Gap>, ApiError> {
    let rows = repository
        .data_gaps_around(
            reader,
            rule,
            scope.org,
            scope.project,
            scope.environment,
            hull.start,
            hull.end,
        )
        .await
        .map_err(ApiError::from)?;
    merged_gaps(scope, rows)
}

/// Gap rows as merged typed gaps; one with a reason this build does not
/// know fails the report closed: dropping it would answer its interval.
pub(super) fn merged_gaps(scope: GapScope, rows: Vec<DataGapRow>) -> Result<Vec<Gap>, ApiError> {
    let gaps = rows
        .into_iter()
        .map(|row| match GapReason::parse(&row.reason) {
            Some(reason) => Ok((row.from_ts, row.to_ts, reason)),
            None => Err(unreadable(scope)),
        })
        .collect::<Result<Vec<Gap>, ApiError>>()?;
    Ok(merge_gaps(gaps))
}

fn unreadable(scope: GapScope) -> ApiError {
    tracing::error!(
        target: "metrilark_api::reports",
        code = "report_gap_unreadable",
        operation = scope.report,
        project_id = %scope.project,
        environment_id = %scope.environment,
        reason = "unknown_gap_reason",
        error = "data_gaps.reason",
        "report gaps unreadable; report refused"
    );
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
}

#[cfg(test)]
#[path = "series_gaps_tests.rs"]
mod tests;
