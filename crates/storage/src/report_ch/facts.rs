//! Day facts of a period: the `agg_day` markers, the dirty cursors and
//! the processing checkpoint.

use super::{AggDayMarker, CHECKPOINT, DAY_MARKERS, DIRTY_CURSORS, DayFacts, SourceCursor};
use crate::clickhouse::AnalyticsHttp;
use chrono::{DateTime, NaiveDate, Utc};
use clickhouse::Row;
use serde::Deserialize;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, Deserialize, Row)]
struct MarkerRow {
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
    metrics_v: u16,
    source_epoch: u32,
    source_txid: u64,
    source_seq: i64,
    events: u64,
}

#[derive(Debug, Clone, Deserialize, Row)]
struct DirtyRow {
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
    journal_epoch: u32,
    journal_txid: u64,
    journal_seq: i64,
}

#[derive(Debug, Clone, Deserialize, Row)]
pub(crate) struct CheckpointRow {
    #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
    pub(crate) processed_until: DateTime<Utc>,
}

/// Load day facts + watermark for routing. Errors are opaque to callers.
pub async fn load_day_facts(
    client: &AnalyticsHttp,
    project: Uuid,
    environment: Uuid,
    generation: u64,
    from: NaiveDate,
    to: NaiveDate,
    stream: &str,
) -> Result<(BTreeMap<NaiveDate, DayFacts>, DateTime<Utc>), String> {
    let markers = client
        .query(DAY_MARKERS)
        .param("project", project)
        .param("environment", environment)
        .param("generation", generation)
        .param("from", from)
        .param("to", to)
        .fetch_all::<MarkerRow>()
        .await
        .map_err(|e| e.to_string())?;

    let dirty = client
        .query(DIRTY_CURSORS)
        .param("project", project)
        .param("environment", environment)
        .param("from", from)
        .param("to", to)
        .fetch_all::<DirtyRow>()
        .await
        .map_err(|e| e.to_string())?;

    let checkpoint = client
        .query(CHECKPOINT)
        .param("stream", stream)
        .fetch_optional::<CheckpointRow>()
        .await
        .map_err(|e| e.to_string())?;

    let mut facts: BTreeMap<NaiveDate, DayFacts> = BTreeMap::new();
    for row in markers {
        facts.entry(row.analytic_date).or_default().marker = Some(AggDayMarker {
            metrics_v: row.metrics_v,
            source: SourceCursor {
                epoch: row.source_epoch,
                txid: row.source_txid,
                seq: row.source_seq,
            },
            events: row.events,
        });
    }
    for row in dirty {
        facts.entry(row.analytic_date).or_default().max_dirty = Some(SourceCursor {
            epoch: row.journal_epoch,
            txid: row.journal_txid,
            seq: row.journal_seq,
        });
    }
    let processed_until = checkpoint
        .map(|c| c.processed_until)
        .unwrap_or_else(|| DateTime::<Utc>::UNIX_EPOCH);
    Ok((facts, processed_until))
}
