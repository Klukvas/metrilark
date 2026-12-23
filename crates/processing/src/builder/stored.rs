//! What ClickHouse holds for a built day, read as `builder`: the stored
//! `agg_day` side of the night verify, the inputs of a freeze digest and the
//! source position of the newest checkpoint.
//! Shared with `restore verify` (ADR-0008 п. 14 step 15), which checks the
//! same values after a restore.
use super::ch::BuildChError;
use super::freeze::DayTotals;
use super::plan::{ProjectDay, SourceCursor};
use super::verify::AggDaySnapshot;
use chrono::NaiveDate;
use clickhouse::Client;
use uuid::Uuid;

#[derive(Debug, clickhouse::Row, serde::Deserialize)]
struct StoredRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    environment_id: Uuid,
    metrics_v: u16,
    visitors: u64,
    visits: u64,
    pageviews: u64,
    events: u64,
    server_events: u64,
}

impl StoredRow {
    fn snapshot(self, analytic_date: NaiveDate) -> AggDaySnapshot {
        AggDaySnapshot {
            project_id: self.project_id,
            environment_id: self.environment_id,
            analytic_date,
            metrics_v: self.metrics_v,
            visitors: self.visitors,
            visits: self.visits,
            pageviews: self.pageviews,
            events: self.events,
            server_events: self.server_events,
        }
    }
}

/// Every stored `agg_day` row of one date (the night verify's input).
pub async fn stored_agg_days(
    client: &Client,
    day: NaiveDate,
) -> Result<Vec<AggDaySnapshot>, BuildChError> {
    let rows = client
        // ch-lint: allow-no-project: worker builder reads every project's stored rows of one day to diff them
        .query(
            "SELECT project_id, environment_id, metrics_v, visitors, visits, pageviews, events, server_events \
             FROM metrilark.agg_day WHERE analytic_date = toDate({day:String})",
        )
        .param("day", day.to_string())
        .fetch_all::<StoredRow>()
        .await?;
    Ok(rows.into_iter().map(|row| row.snapshot(day)).collect())
}

/// The stored `agg_day` row of one project-day.
pub async fn stored_agg_day(
    client: &Client,
    day: ProjectDay,
) -> Result<Option<AggDaySnapshot>, BuildChError> {
    let row = client
        .query(
            "SELECT project_id, environment_id, metrics_v, visitors, visits, pageviews, events, server_events \
             FROM metrilark.agg_day WHERE project_id = {project:UUID} \
               AND environment_id = {environment:UUID} AND analytic_date = toDate({day:String}) LIMIT 1",
        )
        .param("project", day.project_id)
        .param("environment", day.environment_id)
        .param("day", day.analytic_date.to_string())
        .fetch_optional::<StoredRow>()
        .await?;
    Ok(row.map(|row| row.snapshot(day.analytic_date)))
}

/// The `agg_day` totals a freeze digest copies; `None` without a row.
pub async fn agg_totals(
    client: &Client,
    day: ProjectDay,
) -> Result<Option<DayTotals>, BuildChError> {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        visitors: u64,
        visits: u64,
        pageviews: u64,
        events: u64,
    }
    let row = client
        .query(
            "SELECT visitors, visits, pageviews, events FROM metrilark.agg_day \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String}) LIMIT 1",
        )
        .param("project", day.project_id)
        .param("environment", day.environment_id)
        .param("day", day.analytic_date.to_string())
        .fetch_optional::<Row>()
        .await?;
    Ok(row.map(|r| DayTotals {
        visitors: r.visitors as i64,
        visits: r.visits as i64,
        pageviews: r.pageviews as i64,
        events: r.events as i64,
    }))
}

/// The `agg_dim_daily` rows a freeze digest hashes.
pub async fn dim_rows(
    client: &Client,
    day: ProjectDay,
) -> Result<Vec<(String, String, u64)>, BuildChError> {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        dimension: String,
        value: String,
        events: u64,
    }
    let rows = client
        .query(
            "SELECT dimension, value, events FROM metrilark.agg_dim_daily \
             WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String})",
        )
        .param("project", day.project_id)
        .param("environment", day.environment_id)
        .param("day", day.analytic_date.to_string())
        .fetch_all::<Row>()
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.dimension, r.value, r.events))
        .collect())
}

/// The journal position of the stream's newest checkpoint row; a missing
/// txid or seq reads as 0. `None` before the first checkpoint.
pub async fn newest_checkpoint_source(
    client: &Client,
    stream: &str,
) -> Result<Option<SourceCursor>, BuildChError> {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        journal_epoch: u32,
        journal_txid: Option<u64>,
        journal_seq: Option<i64>,
    }
    let row = client
        // ch-lint: allow-no-project: ingest_checkpoint is the global pipeline watermark, no tenant column
        .query(
            "SELECT journal_epoch, journal_txid, journal_seq \
             FROM metrilark.ingest_checkpoint \
             WHERE stream = {stream:String} ORDER BY written_at DESC LIMIT 1",
        )
        .param("stream", stream)
        .fetch_optional::<Row>()
        .await?;
    Ok(row.map(|r| SourceCursor {
        epoch: r.journal_epoch,
        txid: r.journal_txid.unwrap_or(0),
        seq: r.journal_seq.unwrap_or(0),
    }))
}
