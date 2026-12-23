//! A staging report's raw floor (4-07 S20; ADR-0006, «Дополнение 3-10 S10c»;
//! OpenAPI `ReportError`): the later of the project's `raw_floor_date` and
//! the staging floor ClickHouse knows from its own TTL drops, applied to the
//! report context once so `raw_not_retained`, `allowed_period` and the
//! comparison block all start there. Production reports are untouched.

use super::reject_to_api;
use crate::error::ApiError;
use crate::http::App;
use chrono::NaiveDate;
use metrilark_query::{
    FloorObservation, ReportReject, StagingFloorFacts, now as report_now, staging_floor,
    staging_report_raw_floor,
};
use metrilark_storage::projects::ProjectReportContext;
use metrilark_storage::report_ch::RawTable;
use metrilark_storage::staging_floor::{FloorSeen, StagingFloorRead, load_staging_floor};
use uuid::Uuid;

/// The report context of `environment`, with the staging floor folded into
/// `raw_floor_date` for a staging report.
pub(super) async fn with_staging_floor(
    app: &App,
    org: Uuid,
    environment: &str,
    ctx: ProjectReportContext,
) -> Result<ProjectReportContext, ApiError> {
    if RawTable::of_environment(environment) != Some(RawTable::Staging) {
        return Ok(ctx);
    }
    let staging = staging_raw_floor(app, org).await?;
    Ok(ProjectReportContext {
        raw_floor_date: staging_report_raw_floor(ctx.raw_floor_date, staging),
        ..ctx
    })
}

/// The staging floor itself: one ClickHouse read under `query_ro`. Without
/// ClickHouse, or when the read fails, a staging report is 503 — answering
/// without the floor is exactly the false zero this guards against.
pub(crate) async fn staging_raw_floor(app: &App, org: Uuid) -> Result<Option<NaiveDate>, ApiError> {
    let unavailable = || reject_to_api(ReportReject::unavailable());
    let Some(client) = app.query_ch.as_ref() else {
        return Err(unavailable());
    };
    let read = load_staging_floor(client).await.map_err(|error| {
        tracing::warn!(
            target: "metrilark_api::reports",
            code = "staging_floor_read_failed",
            organization_id = %org,
            error = error.cause.as_str(),
            "staging floor clickhouse read failed; staging report unavailable"
        );
        unavailable()
    })?;
    Ok(staging_floor(&facts_of(read), report_now().date_naive()))
}

fn facts_of(read: StagingFloorRead) -> StagingFloorFacts {
    let observation = |seen: FloorSeen| FloorObservation {
        floor: seen.floor,
        observed_at: seen.observed_at,
    };
    StagingFloorFacts {
        dropped: read.dropped.map(observation),
        kept: read.kept.map(observation),
        unknown_since: read.unknown_since,
    }
}
