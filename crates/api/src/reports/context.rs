//! The project's report context in query terms: its environment and raw
//! table, its timezone history and its stored day facts.

use crate::error::ApiError;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use metrilark_ingestion::time::TimezoneHistory;
use metrilark_query::{
    AggDayMarker as QueryMarker, DayFacts as QueryDayFacts, ReportDays, ReportRequest,
    SourceCursor as QueryCursor,
};
use metrilark_storage::report_ch::{RawTable, ReportEnvironment};
use std::collections::BTreeMap;

/// The environment of a report with the raw table its kind reads (3-07:
/// staging rows live in `events_raw_staging`).
pub(super) fn report_environment(
    id: uuid::Uuid,
    environment: &str,
) -> Result<ReportEnvironment, ApiError> {
    let raw = RawTable::of_environment(environment)
        .ok_or_else(|| ApiError::field("query.environment", "invalid_format"))?;
    Ok(ReportEnvironment { id, raw })
}

/// The report's day boundaries: the project's timezone history and floor,
/// and the report's zone when it differs.
pub(super) fn report_days(
    ctx: &metrilark_storage::projects::ProjectReportContext,
    req: &ReportRequest,
) -> Result<ReportDays, ApiError> {
    let history = timezone_history_from_ctx(ctx).map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
        )
    })?;
    let floor = ctx.timezone_floor_date.zip(ctx.timezone_floor_day_start);
    Ok(ReportDays::new(req, history, floor))
}

pub(super) fn timezone_history_from_ctx(
    ctx: &metrilark_storage::projects::ProjectReportContext,
) -> Result<TimezoneHistory, ()> {
    timezone_history_of(ZoneColumns {
        timezone: &ctx.timezone,
        next: ctx.timezone_next.as_deref(),
        switch_at: ctx.timezone_switch_at,
        floor_date: ctx.timezone_floor_date,
        floor_day_start: ctx.timezone_floor_day_start,
    })
}

/// The timezone columns of `public.project`.
pub(super) struct ZoneColumns<'a> {
    pub(super) timezone: &'a str,
    pub(super) next: Option<&'a str>,
    pub(super) switch_at: Option<DateTime<Utc>>,
    pub(super) floor_date: Option<NaiveDate>,
    pub(super) floor_day_start: Option<DateTime<Utc>>,
}

/// A project's timezone history from its control-plane columns; a zone
/// this build does not know or a half-set pair is `Err`.
pub(super) fn timezone_history_of(columns: ZoneColumns<'_>) -> Result<TimezoneHistory, ()> {
    let zone: Tz = columns.timezone.parse().map_err(|_| ())?;
    let pending = match (columns.next, columns.switch_at) {
        (Some(next), Some(at)) => Some((next.parse::<Tz>().map_err(|_| ())?, at)),
        (None, None) => None,
        _ => return Err(()),
    };
    if columns.floor_date.is_some() != columns.floor_day_start.is_some() {
        return Err(());
    }
    Ok(TimezoneHistory::from_control_plane(
        zone,
        columns.floor_date,
        columns.floor_day_start,
        pending,
    ))
}

pub(super) fn to_query_facts(
    input: BTreeMap<NaiveDate, metrilark_storage::report_ch::DayFacts>,
) -> BTreeMap<NaiveDate, QueryDayFacts> {
    input
        .into_iter()
        .map(|(day, f)| {
            (
                day,
                QueryDayFacts {
                    marker: f.marker.map(|m| QueryMarker {
                        metrics_v: m.metrics_v,
                        source: QueryCursor {
                            epoch: m.source.epoch,
                            txid: m.source.txid,
                            seq: m.source.seq,
                        },
                        events: m.events,
                    }),
                    max_dirty: f.max_dirty.map(|c| QueryCursor {
                        epoch: c.epoch,
                        txid: c.txid,
                        seq: c.seq,
                    }),
                },
            )
        })
        .collect()
}
