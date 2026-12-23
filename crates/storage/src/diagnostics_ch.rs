//! ClickHouse counters for the diagnostics screen (diag_daily + diag_purge + quarantine).

use crate::clickhouse::AnalyticsHttp;
use chrono::{DateTime, NaiveDate, Utc};
use clickhouse::Row;
use serde::Deserialize;
use std::collections::BTreeMap;
use uuid::Uuid;

const DIAG_DAILY: &str = include_str!("../../query/src/sql/diag_daily.ch.sql");
const DIAG_PURGE: &str = include_str!("../../query/src/sql/diag_purge.ch.sql");
const QUARANTINE_COUNT: &str = include_str!("../../query/src/sql/quarantine_count.ch.sql");
const CHECKPOINT: &str = include_str!("../../query/src/sql/checkpoint.ch.sql");

#[derive(Debug, Clone, Deserialize, Row)]
struct DiagDailyRow {
    kind: String,
    key: String,
    value: u64,
}

#[derive(Debug, Clone, Deserialize, Row)]
struct DiagPurgeRow {
    kind: String,
    value: u64,
}

#[derive(Debug, Clone, Deserialize, Row)]
struct CountRow {
    value: u64,
}

#[derive(Debug, Clone, Deserialize, Row)]
struct CheckpointRow {
    #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
    processed_until: DateTime<Utc>,
}

/// CH-side counters for one environment / generation (purge-scoped).
#[derive(Debug, Clone, Default)]
pub struct DiagnosticsChCounters {
    pub bots: u64,
    pub events_without_visitor: u64,
    pub quarantined: u64,
    pub privacy_redactions: BTreeMap<String, u64>,
    /// Names from `removed_key` (privacy.md); filtered by caller against registry.
    pub removed_key_names: BTreeMap<String, u64>,
    pub processed_until: Option<DateTime<Utc>>,
}

/// Scope + window for diagnostics CH reads.
#[derive(Debug, Clone, Copy)]
pub struct DiagnosticsChScope<'a> {
    pub project: Uuid,
    pub environment: Uuid,
    pub generation: u64,
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub since: DateTime<Utc>,
    pub stream: &'a str,
}

/// Load diag_daily + diag_purge + live quarantine + checkpoint for diagnostics.
///
/// Scope always includes `generation` so rows of a deleted/restored project (old
/// generation) stay hidden (gate m3-37 / m3-40).
pub async fn load_diagnostics_counters(
    client: &AnalyticsHttp,
    scope: DiagnosticsChScope<'_>,
) -> Result<DiagnosticsChCounters, String> {
    let daily = client
        .query(DIAG_DAILY)
        .param("project", scope.project)
        .param("environment", scope.environment)
        .param("generation", scope.generation)
        .param("from", scope.from)
        .param("to", scope.to)
        .fetch_all::<DiagDailyRow>()
        .await
        .map_err(|e| e.to_string())?;
    let purge = client
        .query(DIAG_PURGE)
        .param("project", scope.project)
        .param("environment", scope.environment)
        .param("generation", scope.generation)
        .param("from", scope.from)
        .param("to", scope.to)
        .fetch_all::<DiagPurgeRow>()
        .await
        .map_err(|e| e.to_string())?;
    let since_s = scope.since.format("%Y-%m-%d %H:%M:%S%.6f").to_string();
    let quarantine = client
        .query(QUARANTINE_COUNT)
        .param("project", scope.project)
        .param("environment", scope.environment)
        .param("generation", scope.generation)
        .param("since", since_s.as_str())
        .param("tz", "UTC")
        .fetch_one::<CountRow>()
        .await
        .map_err(|e| e.to_string())?;
    let checkpoint = client
        .query(CHECKPOINT)
        .param("stream", scope.stream)
        .fetch_optional::<CheckpointRow>()
        .await
        .map_err(|e| e.to_string())?;

    let mut out = DiagnosticsChCounters {
        processed_until: checkpoint.map(|c| c.processed_until),
        quarantined: quarantine.value,
        ..DiagnosticsChCounters::default()
    };
    for row in daily {
        match row.kind.as_str() {
            "bot_events" => out.bots = out.bots.saturating_add(row.value),
            "no_visitor_events" => {
                out.events_without_visitor = out.events_without_visitor.saturating_add(row.value)
            }
            "redaction_rule" => {
                *out.privacy_redactions.entry(row.key).or_default() += row.value;
            }
            "removed_key" => {
                *out.removed_key_names.entry(row.key).or_default() += row.value;
            }
            // redacted_key counts are replacements on registry keys; fold into privacy map.
            "redacted_key" => {
                *out.privacy_redactions.entry(row.key).or_default() += row.value;
            }
            _ => {}
        }
    }
    for row in purge {
        if row.kind == "quarantine_purged" {
            out.quarantined = out.quarantined.saturating_add(row.value);
        }
    }
    Ok(out)
}
