//! One object per UTC day: the day's sealed `usage_ledger` hours (the row
//! shape of `ledger_archive_load`) and the `usage_adjustment` rows created
//! that day, without `reason`, `actor` or `ref`. The object is written once;
//! `.done` carries the sha256 of the first version, so a repeat after a lost
//! answer or a crash between the two writes never changes what restore checks.

use super::ARCHIVE_FORMAT as FORMAT;
use super::{ArchiveStore, LockPolicy, StoreError, done_day, done_key, object_key};
use crate::cp::{CpError, read_sealed_until};
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::BTreeSet;
use std::sync::Arc;
use thiserror::Error;

/// Days behind the newest archivable one that a run still fills in after
/// downtime; older gaps are the operator's (they show as missing `.done`).
pub const BACKFILL_DAYS: i64 = 14;
/// Adjustments carry `created_at = now()` of their transaction: a day is
/// read only after a transaction begun before midnight has long committed.
const SETTLE: Duration = Duration::hours(1);

#[derive(Debug, Error)]
pub enum ArchiveError {
    #[error(transparent)]
    Cp(#[from] CpError),
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The stored object is not an archive of this format.
    #[error("ledger_archive_object_unreadable")]
    Unreadable,
    #[error("ledger_archive_cursor_changed")]
    Changed,
}

impl ArchiveError {
    /// A stable code for logs; the cause never carries SQL or keys.
    pub fn code(&self) -> &'static str {
        match self {
            ArchiveError::Cp(_) => "ledger_archive_control_plane",
            ArchiveError::Store(error) => error.code(),
            ArchiveError::Changed => "ledger_archive_cursor_changed",
            ArchiveError::Unreadable => "ledger_archive_object_unreadable",
        }
    }
}

impl From<sqlx::Error> for ArchiveError {
    fn from(error: sqlx::Error) -> Self {
        ArchiveError::Cp(CpError::Sql(error))
    }
}

/// What a run did for one day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveDayOutcome {
    Written {
        usage_rows: usize,
        adjustment_rows: usize,
    },
    /// The object was already there (an earlier run stopped before `.done`):
    /// `.done` now records the sha256 of that first version.
    DoneForStoredObject,
}

/// The full interval attempted by a successful scheduled run, including
/// days already marked done. A range is a candidate for backup only:
/// callers must verify both original versions for every day separately.
#[derive(Debug)]
pub struct ArchiveRun {
    origin: crate::types::Origin,
    window: Window,
}

#[derive(Debug)]
pub(super) struct Window {
    pub(super) as_of: DateTime<Utc>,
    pub(super) sealed_until: DateTime<Utc>,
    pub(super) from: NaiveDate,
    pub(super) through: NaiveDate,
    pub(super) written: Vec<(NaiveDate, ArchiveDayOutcome)>,
}

impl ArchiveRun {
    pub fn matches_origin(&self, dataset: uuid::Uuid, activation: uuid::Uuid, epoch: i32) -> bool {
        self.origin.dataset_id == dataset
            && self.origin.activation_id == activation
            && self.origin.epoch == epoch
    }
    pub fn as_of(&self) -> DateTime<Utc> {
        self.window.as_of
    }
    pub fn sealed_until(&self) -> DateTime<Utc> {
        self.window.sealed_until
    }
    pub fn from_day(&self) -> NaiveDate {
        self.window.from
    }
    pub fn through_day(&self) -> NaiveDate {
        self.window.through
    }
    pub fn into_written(self) -> Vec<(NaiveDate, ArchiveDayOutcome)> {
        self.window.written
    }
}

pub struct LedgerArchiveWriter {
    pool: PgPool,
    store: Arc<dyn ArchiveStore>,
    lock: LockPolicy,
}

impl std::fmt::Debug for LedgerArchiveWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LedgerArchiveWriter")
            .field("lock", &self.lock)
            .finish_non_exhaustive()
    }
}

impl LedgerArchiveWriter {
    /// `pool` is the `ledger_writer` login.
    pub fn new(pool: PgPool, store: Arc<dyn ArchiveStore>, lock: LockPolicy) -> Self {
        Self { pool, store, lock }
    }

    /// Archives every finished, sealed day of the backfill window without a
    /// `.done`, oldest first; the first failure stops the run.
    pub async fn run_due(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<(NaiveDate, ArchiveDayOutcome)>, ArchiveError> {
        Ok(self
            .run_at_seal(now, read_sealed_until(&self.pool).await?)
            .await?
            .map(|w| w.written)
            .unwrap_or_default())
    }

    /// The scheduled worker supplies neither dates nor a cursor.
    pub async fn run_scheduled(&self) -> Result<Option<ArchiveRun>, ArchiveError> {
        self.run_checked(|_, _| true).await
    }

    pub(super) async fn run_checked(
        &self,
        accept: impl FnOnce(&crate::types::Origin, Option<DateTime<Utc>>) -> bool,
    ) -> Result<Option<ArchiveRun>, ArchiveError> {
        let now = Utc::now();
        let (origin, seal) = self.context().await?;
        if !accept(&origin, seal) {
            return Err(ArchiveError::Changed);
        }
        let Some(window) = self.run_at_seal(now, seal).await? else {
            return Ok(None);
        };
        // Do not hold a connection during remote writes. A concurrent
        // change of origin or sealed horizon prevents issuing the range.
        let (after, current) = self.context().await?;
        if after != origin || current != seal {
            return Err(ArchiveError::Changed);
        }
        Ok(Some(ArchiveRun { origin, window }))
    }

    async fn context(&self) -> Result<(crate::types::Origin, Option<DateTime<Utc>>), ArchiveError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await?;
        let (origin, _, _) = crate::restore_capture::cursor_fields(&mut tx)
            .await?
            .ok_or(CpError::MissingCursor)?;
        let seal = read_sealed_until(&mut *tx).await?;
        tx.commit().await?;
        Ok((origin, seal))
    }

    pub(super) async fn run_at_seal(
        &self,
        now: DateTime<Utc>,
        seal: Option<DateTime<Utc>>,
    ) -> Result<Option<Window>, ArchiveError> {
        let Some(sealed_until) = seal else {
            return Ok(None);
        };
        let (from, through) = scheduled_days(now, sealed_until).ok_or(ArchiveError::Unreadable)?;
        let done: BTreeSet<NaiveDate> = self
            .store
            .list()
            .await?
            .iter()
            .filter_map(|key| done_day(key))
            .collect();
        let mut written = Vec::new();
        for day in from.iter_days().take(BACKFILL_DAYS as usize) {
            if !done.contains(&day) {
                written.push((day, self.archive_day(day, now).await?));
            }
        }
        Ok(Some(Window {
            as_of: now,
            sealed_until,
            from,
            through,
            written,
        }))
    }

    /// Writes the day's object (unless stored) and then its `.done`.
    pub async fn archive_day(
        &self,
        day: NaiveDate,
        now: DateTime<Utc>,
    ) -> Result<ArchiveDayOutcome, ArchiveError> {
        let key = object_key(day);
        let retain_until = self.lock.retain_until(now);
        let (stored, outcome) = match self.store.get(&key).await? {
            Some(stored) => (stored, ArchiveDayOutcome::DoneForStoredObject),
            None => {
                let body = self.day_object(day).await?;
                let written = self.put_once(&key, body, retain_until).await?;
                let (usage_rows, adjustment_rows) = row_counts(&written)?;
                let outcome = ArchiveDayOutcome::Written {
                    usage_rows,
                    adjustment_rows,
                };
                (written, outcome)
            }
        };
        let done = done_body(day, &key, &stored, now)?;
        self.put_once(&done_key(day), done, retain_until).await?;
        Ok(outcome)
    }

    /// PUT if absent; on a taken key the stored bytes are the first version.
    async fn put_once(
        &self,
        key: &str,
        body: Vec<u8>,
        retain_until: Option<DateTime<Utc>>,
    ) -> Result<Vec<u8>, ArchiveError> {
        match self.store.put_new(key, body.clone(), retain_until).await {
            Ok(()) => Ok(body),
            Err(StoreError::Precondition) => self
                .store
                .get(key)
                .await?
                .ok_or(ArchiveError::Store(StoreError::OutcomeUnknown)),
            Err(error) => Err(error.into()),
        }
    }

    async fn day_object(&self, day: NaiveDate) -> Result<Vec<u8>, ArchiveError> {
        let from = day.and_time(NaiveTime::MIN).and_utc();
        let to = from + Duration::days(1);
        let usage = usage_rows(&self.pool, from, to).await?;
        let adjustments = adjustment_rows(&self.pool, from, to).await?;
        let object = json!({
            "format": FORMAT,
            "day": day.format("%Y-%m-%d").to_string(),
            "usage": usage,
            "adjustments": adjustments,
        });
        Ok(object.to_string().into_bytes())
    }
}

/// The worker and publisher derive both edges from the same clock and seal.
pub(super) fn scheduled_days(
    now: DateTime<Utc>,
    sealed: DateTime<Utc>,
) -> Option<(NaiveDate, NaiveDate)> {
    let through = last_archivable_day(now, Some(sealed))?;
    let from = through.checked_sub_signed(Duration::days(BACKFILL_DAYS - 1))?;
    Some((from, through))
}

/// The newest day whose 24 hours are all sealed and which ended more than
/// [`SETTLE`] ago. `sealed_until` is the last sealed hour (inclusive, as in
/// `ledger_archive_load`).
pub(crate) fn last_archivable_day(
    now: DateTime<Utc>,
    sealed_until: Option<DateTime<Utc>>,
) -> Option<NaiveDate> {
    let sealed_end = sealed_until?.checked_add_signed(Duration::hours(1))?;
    let by_seal = sealed_end.date_naive().pred_opt()?;
    let by_clock = now.checked_sub_signed(SETTLE)?.date_naive().pred_opt()?;
    Some(by_seal.min(by_clock))
}

fn row_counts(object: &[u8]) -> Result<(usize, usize), ArchiveError> {
    let value: Value = serde_json::from_slice(object).map_err(|_| ArchiveError::Unreadable)?;
    let count = |field: &str| value.get(field).and_then(Value::as_array).map(Vec::len);
    match (
        value.get("format").and_then(Value::as_str),
        count("usage"),
        count("adjustments"),
    ) {
        (Some(FORMAT), Some(usage), Some(adjustments)) => Ok((usage, adjustments)),
        _ => Err(ArchiveError::Unreadable),
    }
}

fn done_body(
    day: NaiveDate,
    key: &str,
    object: &[u8],
    now: DateTime<Utc>,
) -> Result<Vec<u8>, ArchiveError> {
    let (usage_rows, adjustment_rows) = row_counts(object)?;
    let sha256: String = Sha256::digest(object)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let done = json!({
        "format": FORMAT,
        "day": day.format("%Y-%m-%d").to_string(),
        "object": key,
        "sha256": sha256,
        "bytes": object.len(),
        "usage_rows": usage_rows,
        "adjustment_rows": adjustment_rows,
        "done_at": now,
    });
    Ok(done.to_string().into_bytes())
}

async fn usage_rows(
    pool: &PgPool,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<Value>, ArchiveError> {
    let rows = sqlx::query!(
        "/*cp:ledger_archive_usage*/ SELECT organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units FROM public.usage_ledger WHERE hour_utc>=$1 AND hour_utc<$2 ORDER BY hour_utc,organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version",
        from,
        to
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            json!({
                "organization_id": row.organization_id,
                "environment_id": row.environment_id,
                "env_kind": row.env_kind,
                "source_class": row.source_class,
                "bill_class": row.bill_class,
                "tariff_rules_version": row.tariff_rules_version,
                "hour_utc": row.hour_utc,
                "units": row.units,
            })
        })
        .collect())
}

async fn adjustment_rows(
    pool: &PgPool,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<Value>, ArchiveError> {
    let rows = sqlx::query!(
        "/*cp:ledger_archive_adjustments*/ SELECT id,organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,window_start,units,kind,created_at FROM public.usage_adjustment WHERE created_at>=$1 AND created_at<$2 ORDER BY created_at,id",
        from,
        to
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.id,
                "organization_id": row.organization_id,
                "environment_id": row.environment_id,
                "env_kind": row.env_kind,
                "source_class": row.source_class,
                "bill_class": row.bill_class,
                "tariff_rules_version": row.tariff_rules_version,
                "hour_utc": row.hour_utc,
                "window_start": row.window_start,
                "units": row.units,
                "kind": row.kind,
                "created_at": row.created_at,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("time")
            .with_timezone(&Utc)
    }

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").expect("day")
    }

    #[test]
    fn a_day_is_archived_once_sealed_and_settled() {
        let now = at("2026-12-16T09:00:00Z");
        // Hour 23:00 of the 15th sealed: the 15th is complete.
        assert_eq!(
            last_archivable_day(now, Some(at("2026-12-15T23:00:00Z"))),
            Some(day("2026-12-15"))
        );
        // 22:00 is the last sealed hour: the 15th still lacks one.
        assert_eq!(
            last_archivable_day(now, Some(at("2026-12-15T22:00:00Z"))),
            Some(day("2026-12-14"))
        );
        // Sealed ahead of the clock: the clock and its settle margin decide.
        assert_eq!(
            last_archivable_day(at("2026-12-16T00:30:00Z"), Some(at("2026-12-16T05:00:00Z"))),
            Some(day("2026-12-14"))
        );
        assert_eq!(last_archivable_day(now, None), None);
    }

    #[test]
    fn done_records_the_sha256_and_counts_of_the_object() {
        let object =
            json!({"format": FORMAT, "day": "2026-12-15", "usage": [{}, {}], "adjustments": []})
                .to_string()
                .into_bytes();
        let done = done_body(
            day("2026-12-15"),
            "ledger/2026-12-15.json",
            &object,
            at("2026-12-16T02:00:00Z"),
        )
        .expect("done");
        let done: Value = serde_json::from_slice(&done).expect("json");
        let expected: String = Sha256::digest(&object)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(done["sha256"], json!(expected));
        assert_eq!(
            (done["usage_rows"].clone(), done["adjustment_rows"].clone()),
            (json!(2), json!(0))
        );
        assert!(
            done_body(
                day("2026-12-15"),
                "k",
                b"not json",
                at("2026-12-16T02:00:00Z")
            )
            .is_err()
        );
    }
}
