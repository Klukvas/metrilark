//! Idempotent ClickHouse writes for raw/staging/quarantine/checkpoint (ADR-0006 §3).
//!
//! Checkpoint INSERT happens here; PG CAS is owned by the cycle. Re-inserting the
//! same `ReplacingMergeTree(ver)` rows must not change the `FINAL` set (#6).

use crate::checkpoint::{CheckpointRow, IngestCheckpoint};
use crate::errors::{WriteClass, classify_clickhouse_error};
use crate::mapping::{QuarantineRow, RawEvent, RawTarget};
use chrono::{DateTime, NaiveDate, Utc};
use clickhouse::{Client, Row};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;
use uuid::Uuid;

/// RowBinary-compatible `dirty_days` row (ADR-0006 §3 / data-model).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Row)]
pub struct DirtyDayRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub environment_id: Uuid,
    #[serde(with = "clickhouse::serde::chrono::date")]
    pub analytic_date: NaiveDate,
    pub journal_epoch: u32,
    pub journal_txid: u64,
    pub journal_seq: i64,
    #[serde(with = "clickhouse::serde::chrono::datetime")]
    pub inserted_at: DateTime<Utc>,
}

/// Journal cursor `(journal_epoch, journal_txid, journal_seq)`, compared as a
/// tuple (ADR-0006 «Маршрутизация дня»).
pub type JournalCursor = (u32, u64, i64);

/// The days one write makes dirty (ADR-0006 «Запись» п. 3): one `dirty_days`
/// row per (project, environment, `analytic_date`) with the greatest cursor
/// noted for it. Only `events_raw` rows count: staging environments are not
/// built into aggregates and diagnostics never enter them (ADR-0006 §6,
/// review 3-07 M1), so a row of `events_raw_staging` dirties no day. The
/// worker cycle notes the batch's last cursor for every day; quarantine
/// reprocessing notes each row's own.
#[derive(Debug, Default)]
pub struct DirtyDays {
    days: BTreeMap<(Uuid, Uuid, NaiveDate), JournalCursor>,
}

impl DirtyDays {
    /// The days of a batch's `events_raw` rows, all written with `cursor`.
    pub fn of_production(rows: &[RawEvent], cursor: JournalCursor) -> Self {
        let mut days = Self::default();
        for row in rows {
            days.note(RawTarget::Production, row, cursor);
        }
        days
    }

    /// Notes the day of a row written to `target` with `cursor`.
    pub fn note(&mut self, target: RawTarget, row: &RawEvent, cursor: JournalCursor) {
        if target == RawTarget::Production {
            self.note_day(
                (row.project_id, row.environment_id, row.analytic_date),
                cursor,
            );
        }
    }

    fn note_day(&mut self, day: (Uuid, Uuid, NaiveDate), cursor: JournalCursor) {
        self.days
            .entry(day)
            .and_modify(|existing| *existing = (*existing).max(cursor))
            .or_insert(cursor);
    }

    pub fn into_rows(self, inserted_at: DateTime<Utc>) -> Vec<DirtyDayRow> {
        self.days
            .into_iter()
            .map(
                |((project_id, environment_id, analytic_date), (epoch, txid, seq))| DirtyDayRow {
                    project_id,
                    environment_id,
                    analytic_date,
                    journal_epoch: epoch,
                    journal_txid: txid,
                    journal_seq: seq,
                    inserted_at,
                },
            )
            .collect()
    }
}

#[derive(Debug, Error)]
pub enum AnalyticsWriteError {
    #[error("clickhouse temporary: {0}")]
    Temporary(clickhouse::error::Error),
    #[error("clickhouse deterministic {code}")]
    Deterministic {
        code: String,
        #[source]
        source: clickhouse::error::Error,
    },
    #[error("mapping/quarantine: {0}")]
    Mapping(String),
}

impl AnalyticsWriteError {
    pub fn classify(error: clickhouse::error::Error) -> Self {
        match classify_clickhouse_error(&error) {
            WriteClass::Temporary => Self::Temporary(error),
            WriteClass::Deterministic { code } => Self::Deterministic {
                code,
                source: error,
            },
        }
    }

    pub fn is_deterministic(&self) -> bool {
        matches!(self, Self::Deterministic { .. })
    }

    pub fn deterministic_code(&self) -> Option<&str> {
        match self {
            Self::Deterministic { code, .. } => Some(code.as_str()),
            _ => None,
        }
    }

    pub fn is_temporary(&self) -> bool {
        matches!(self, Self::Temporary(_))
    }
}

/// One producer cycle's durable CH side (before PG CAS).
#[derive(Debug, Clone, Default)]
pub struct WriteBatch {
    pub production: Vec<RawEvent>,
    pub staging: Vec<RawEvent>,
    pub quarantine: Vec<QuarantineRow>,
    pub dirty_days: Vec<DirtyDayRow>,
    pub checkpoint: Option<IngestCheckpoint>,
}

impl WriteBatch {
    pub fn push_raw(&mut self, target: RawTarget, row: RawEvent) {
        match target {
            RawTarget::Production => self.production.push(row),
            RawTarget::Staging => self.staging.push(row),
        }
    }
}

/// Crash-boundary stop points for process tests (E5 / ADR-0001 §8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteStopAfter {
    /// Stop after raw/staging INSERT, before quarantine/checkpoint.
    Raw,
    /// Stop after quarantine (if any) and before checkpoint.
    BeforeCheckpoint,
    /// Full durable CH write including checkpoint (default).
    Checkpoint,
}

/// Process-test seam: fail `insert_raw` with a deterministic code when a batch
/// contains any listed `event_id` (E5 bisect / quarantine path).
#[derive(Debug, Clone, Default)]
pub struct RawInsertFault {
    pub event_ids: BTreeSet<String>,
    pub code: String,
}

/// Thin RowBinary writer. The client must log in as ClickHouse `worker`
/// (or a test user with the same INSERT grants) with receive/send timeouts.
#[derive(Debug, Clone)]
pub struct AnalyticsWriter {
    client: Client,
    raw_fault: Option<RawInsertFault>,
}

impl AnalyticsWriter {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            raw_fault: None,
        }
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Install a deterministic raw-insert fault for process/integration tests.
    pub fn with_raw_fault(mut self, fault: RawInsertFault) -> Self {
        self.raw_fault = Some(fault);
        self
    }

    /// Insert raw/staging/quarantine then checkpoint. Empty batches skip the
    /// corresponding INSERT; checkpoint may still be written on an empty cycle.
    pub async fn write_batch(&self, batch: &WriteBatch) -> Result<(), AnalyticsWriteError> {
        self.write_batch_until(batch, WriteStopAfter::Checkpoint)
            .await
    }

    /// Process-test helper: durable CH write with an intentional stop boundary.
    pub async fn write_batch_until(
        &self,
        batch: &WriteBatch,
        stop: WriteStopAfter,
    ) -> Result<(), AnalyticsWriteError> {
        if !batch.production.is_empty() {
            self.insert_raw(RawTarget::Production.table(), &batch.production)
                .await?;
        }
        if !batch.staging.is_empty() {
            self.insert_raw(RawTarget::Staging.table(), &batch.staging)
                .await?;
        }
        if stop == WriteStopAfter::Raw {
            return Ok(());
        }
        if !batch.quarantine.is_empty() {
            self.insert_quarantine(&batch.quarantine).await?;
        }
        if !batch.dirty_days.is_empty() {
            self.insert_dirty_days(&batch.dirty_days).await?;
        }
        if stop == WriteStopAfter::BeforeCheckpoint {
            return Ok(());
        }
        if let Some(checkpoint) = &batch.checkpoint {
            self.insert_checkpoint(checkpoint).await?;
        }
        Ok(())
    }

    pub async fn insert_raw(
        &self,
        table: &str,
        rows: &[RawEvent],
    ) -> Result<(), AnalyticsWriteError> {
        if let Some(fault) = &self.raw_fault
            && rows
                .iter()
                .any(|row| fault.event_ids.contains(&row.event_id))
        {
            return Err(AnalyticsWriteError::Deterministic {
                code: fault.code.clone(),
                source: clickhouse::error::Error::BadResponse(format!(
                    "Code: 53. DB::Exception: test fault ({})",
                    fault.code
                )),
            });
        }
        let mut insert = self
            .client
            .insert::<RawEvent>(table)
            .await
            .map_err(AnalyticsWriteError::classify)?;
        for row in rows {
            insert
                .write(row)
                .await
                .map_err(AnalyticsWriteError::classify)?;
        }
        insert.end().await.map_err(AnalyticsWriteError::classify)?;
        Ok(())
    }

    pub async fn insert_quarantine(
        &self,
        rows: &[QuarantineRow],
    ) -> Result<(), AnalyticsWriteError> {
        let mut insert = self
            .client
            .insert::<QuarantineRow>("quarantine")
            .await
            .map_err(AnalyticsWriteError::classify)?;
        for row in rows {
            insert
                .write(row)
                .await
                .map_err(AnalyticsWriteError::classify)?;
        }
        insert.end().await.map_err(AnalyticsWriteError::classify)?;
        Ok(())
    }

    pub async fn insert_checkpoint(
        &self,
        checkpoint: &IngestCheckpoint,
    ) -> Result<(), AnalyticsWriteError> {
        let row: CheckpointRow = checkpoint.clone().into_row();
        let mut insert = self
            .client
            .insert::<CheckpointRow>("ingest_checkpoint")
            .await
            .map_err(AnalyticsWriteError::classify)?;
        insert
            .write(&row)
            .await
            .map_err(AnalyticsWriteError::classify)?;
        insert.end().await.map_err(AnalyticsWriteError::classify)?;
        Ok(())
    }

    pub async fn insert_dirty_days(&self, rows: &[DirtyDayRow]) -> Result<(), AnalyticsWriteError> {
        let mut insert = self
            .client
            .insert::<DirtyDayRow>("dirty_days")
            .await
            .map_err(AnalyticsWriteError::classify)?;
        for row in rows {
            insert
                .write(row)
                .await
                .map_err(AnalyticsWriteError::classify)?;
        }
        insert.end().await.map_err(AnalyticsWriteError::classify)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::WriteClass;

    #[test]
    fn dirty_days_one_row_per_day_with_the_greatest_cursor() {
        let (project, production, other) =
            (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let day = NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
        let next = day.succ_opt().unwrap();
        let at = DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap();
        let mut days = DirtyDays::default();
        days.note_day((project, production, day), (1, 10, 5));
        days.note_day((project, production, day), (1, 9, 7));
        days.note_day((project, production, day), (2, 1, 1));
        days.note_day((project, other, day), (1, 10, 5));
        days.note_day((project, production, next), (1, 10, 6));
        let row =
            |environment, analytic_date, (journal_epoch, journal_txid, journal_seq)| DirtyDayRow {
                project_id: project,
                environment_id: environment,
                analytic_date,
                journal_epoch,
                journal_txid,
                journal_seq,
                inserted_at: at,
            };
        assert_eq!(
            days.into_rows(at),
            vec![
                row(production, day, (2, 1, 1)),
                row(production, next, (1, 10, 6)),
                row(other, day, (1, 10, 5)),
            ]
        );
    }

    #[test]
    fn classify_unknown_is_temporary() {
        let err = clickhouse::error::Error::BadResponse("Code: 252. TOO_MANY_PARTS".into());
        let classified = AnalyticsWriteError::classify(err);
        assert!(classified.is_temporary());
        assert!(!classified.is_deterministic());
    }

    #[test]
    fn classify_type_mismatch_is_deterministic() {
        let err =
            clickhouse::error::Error::BadResponse("Code: 53. DB::Exception: TYPE_MISMATCH".into());
        let classified = AnalyticsWriteError::classify(err);
        assert_eq!(classified.deterministic_code(), Some("TYPE_MISMATCH"));
        assert_eq!(
            classify_clickhouse_error(&clickhouse::error::Error::TimedOut),
            WriteClass::Temporary
        );
    }
}
