//! Restore step 9, the `ledger/` archive (ADR-0008 п. 7, metering.md «Архив
//! `ledger/`»): every day whose `.done` exists and whose last hour is newer
//! than the restored `sealed_until` is read, checked against the sha256 of
//! its first `.done`, and only then loaded day by day, oldest first, through
//! `ledger_archive_load` under `cp_restore`. A digest or shape mismatch on
//! any day stops the step before the first write. A repeat is idempotent:
//! loaded days are no longer newer, and the helper skips equal rows.

use super::{archive_record::Manifest, sha256};
#[path = "archive_projection.rs"]
mod projection;
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use metrilark_metering::archive::{ArchiveStore, StoreError, done_day, done_key, object_key};
use metrilark_processing::sqlx_error_class;
pub(crate) use projection::Projection;
use serde_json::Value;
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use thiserror::Error;
use uuid::Uuid;

/// Why step 9 stopped; nothing was loaded unless the error is `Load`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ArchiveLoadError {
    #[error("ledger archive store: {}", .0.code())]
    Store(StoreError),
    #[error("ledger archive {0}: object missing for its .done")]
    ObjectMissing(NaiveDate),
    #[error("ledger archive {0}: .done unreadable")]
    DoneUnreadable(NaiveDate),
    #[error("ledger archive {0}: sha256 differs from the first .done")]
    DigestMismatch(NaiveDate),
    #[error("ledger archive {0}: object unreadable or counts differ from .done")]
    ObjectUnreadable(NaiveDate),
    #[error("ledger archive dates differ from the expected inventory")]
    InventoryMismatch,
    #[error("ledger archive totals overflow")]
    TotalsOverflow,
    #[error("ledger_archive_load {day}: {class}")]
    Load { day: NaiveDate, class: &'static str },
}

impl From<StoreError> for ArchiveLoadError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// One day checked against its `.done`; `usage` is the helper's `rows`.
#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedDay {
    pub day: NaiveDate,
    pub object_key: String,
    pub sha256: [u8; 32],
    pub usage: Value,
    pub usage_rows: usize,
    pub adjustment_rows: usize,
}

/// What `restore plan` shows and `restore run` loads.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchivePlan {
    pub days: Vec<VerifiedDay>,
    /// Archived usage units per organization over the days to load.
    pub totals: BTreeMap<Uuid, i64>,
}

/// Read-only, whole UTC days. These are gross usage counts, not a forecast
/// of the rows the helper can insert or a receipt authorizing a load.
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct ArchivePreview {
    pub from: NaiveDate,
    pub through: NaiveDate,
    pub sha256_by_day: BTreeMap<NaiveDate, String>,
    pub units_by_organization: BTreeMap<Uuid, i64>,
}

/// The caller supplies both inclusive dates independently of the listing.
/// A missing first or last day must not silently shorten the report.
pub async fn preview_archive(
    store: &metrilark_storage::ledger_archive::S3LedgerArchive,
    from: NaiveDate,
    through: NaiveDate,
) -> Result<ArchivePreview, ArchiveLoadError> {
    preview_pinned(store, from, through, |day| store.first_done(day)).await
}

async fn preview_pinned<F: Future<Output = Result<Vec<u8>, StoreError>>>(
    store: &dyn ArchiveStore,
    from: NaiveDate,
    through: NaiveDate,
    mut first_done: impl FnMut(NaiveDate) -> F,
) -> Result<ArchivePreview, ArchiveLoadError> {
    if through < from {
        return Err(ArchiveLoadError::InventoryMismatch);
    }
    let mut sha256_by_day = BTreeMap::new();
    let mut units_by_organization = BTreeMap::new();
    let mut day = from;
    loop {
        // Discard the previous day's rows before getting the next object.
        let verified = pinned_day(store, day, first_done(day).await?).await?;
        add_organization_totals(&mut units_by_organization, &verified)?;
        sha256_by_day.insert(day, super::hex(&verified.sha256));
        if day == through {
            break;
        }
        day = day.succ_opt().ok_or(ArchiveLoadError::InventoryMismatch)?;
    }
    Ok(ArchivePreview {
        from,
        through,
        sha256_by_day,
        units_by_organization,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadedDay {
    pub day: NaiveDate,
    pub inserted: i64,
    pub skipped: i64,
}

/// The day's last hour; `sealed_until` is the last sealed hour, inclusive.
fn last_hour(day: NaiveDate) -> DateTime<Utc> {
    day.and_time(NaiveTime::MIN).and_utc() + chrono::Duration::hours(23)
}

/// Days with a `.done` that hold an hour after `sealed_until`, oldest first.
pub fn days_newer_than(keys: &[String], sealed_until: Option<DateTime<Utc>>) -> Vec<NaiveDate> {
    let days: BTreeSet<NaiveDate> = keys
        .iter()
        .filter_map(|key| done_day(key))
        .filter(|day| sealed_until.is_none_or(|sealed| last_hour(*day) > sealed))
        .collect();
    days.into_iter().collect()
}

/// Independent inclusive UTC bounds come from the recovery plan. Listing
/// keys can detect surprises but cannot prove a deleted day never existed.
pub async fn read_archive(
    store: &metrilark_storage::ledger_archive::S3LedgerArchive,
    sealed_until: Option<DateTime<Utc>>,
    from: NaiveDate,
    through: NaiveDate,
) -> Result<ArchivePlan, ArchiveLoadError> {
    read_pinned(store, sealed_until, from, through, |day| {
        store.first_done(day)
    })
    .await
}

async fn read_pinned<F: Future<Output = Result<Vec<u8>, StoreError>>>(
    store: &dyn ArchiveStore,
    sealed_until: Option<DateTime<Utc>>,
    from: NaiveDate,
    through: NaiveDate,
    mut first_done: impl FnMut(NaiveDate) -> F,
) -> Result<ArchivePlan, ArchiveLoadError> {
    if through < from {
        return Err(ArchiveLoadError::InventoryMismatch);
    }
    let keys = store.list().await?;
    let visible = days_newer_than(&keys, sealed_until);
    let first = match sealed_until {
        Some(sealed) if sealed >= last_hour(through) => None,
        Some(sealed) if sealed >= last_hour(sealed.date_naive()) => sealed.date_naive().succ_opt(),
        Some(sealed) => Some(sealed.date_naive()),
        None => Some(from),
    };
    let expected = first.map_or(0, |day| (through - day.max(from)).num_days() + 1);
    if i64::try_from(visible.len()) != Ok(expected)
        || visible.first().is_some_and(|d| *d < from)
        || visible.last().is_some_and(|d| *d > through)
    {
        return Err(ArchiveLoadError::InventoryMismatch);
    }
    let mut days = Vec::new();
    for day in visible {
        days.push(pinned_day(store, day, first_done(day).await?).await?);
    }
    let mut totals = BTreeMap::new();
    for day in &days {
        add_organization_totals(&mut totals, day)?;
    }
    Ok(ArchivePlan { days, totals })
}

async fn pinned_day(
    store: &dyn ArchiveStore,
    day: NaiveDate,
    first: Vec<u8>,
) -> Result<VerifiedDay, ArchiveLoadError> {
    let done = store
        .get(&done_key(day))
        .await?
        .ok_or(ArchiveLoadError::DoneUnreadable(day))?;
    let record = Manifest::decode(day, &done).ok_or(ArchiveLoadError::DoneUnreadable(day))?;
    if first != done {
        return Err(ArchiveLoadError::DigestMismatch(day));
    }
    let object = store
        .get(&object_key(day))
        .await?
        .ok_or(ArchiveLoadError::ObjectMissing(day))?;
    verify_object(day, record, &object)
}

/// Checks one day's object against its `.done` (digest, size, format, day,
/// row counts).
pub fn verify_day(
    day: NaiveDate,
    done: &[u8],
    object: &[u8],
) -> Result<VerifiedDay, ArchiveLoadError> {
    let record = Manifest::decode(day, done).ok_or(ArchiveLoadError::DoneUnreadable(day))?;
    verify_object(day, record, object)
}

fn verify_object(
    day: NaiveDate,
    record: Manifest,
    object: &[u8],
) -> Result<VerifiedDay, ArchiveLoadError> {
    let digest = sha256(object);
    if digest != record.sha256 || object.len() != record.bytes {
        return Err(ArchiveLoadError::DigestMismatch(day));
    }
    let usage = record
        .usage(day, object)
        .ok_or(ArchiveLoadError::ObjectUnreadable(day))?;
    Ok(VerifiedDay {
        day,
        object_key: object_key(day),
        sha256: digest,
        usage,
        usage_rows: record.usage_rows,
        adjustment_rows: record.adjustment_rows,
    })
}

/// Units per organization; a row without an organization or with negative
/// or non-integer units is unreadable (the helper would refuse it too).
fn add_organization_totals(
    totals: &mut BTreeMap<Uuid, i64>,
    day: &VerifiedDay,
) -> Result<(), ArchiveLoadError> {
    for row in day.usage.as_array().into_iter().flatten() {
        let organization = row
            .get("organization_id")
            .and_then(Value::as_str)
            .and_then(|text| Uuid::parse_str(text).ok());
        let units = row
            .get("units")
            .and_then(Value::as_i64)
            .filter(|units| *units >= 0);
        let (Some(organization), Some(units)) = (organization, units) else {
            return Err(ArchiveLoadError::ObjectUnreadable(day.day));
        };
        let total: &mut i64 = totals.entry(organization).or_default();
        *total = total
            .checked_add(units)
            .ok_or(ArchiveLoadError::TotalsOverflow)?;
    }
    Ok(())
}

/// The control-plane side of the load; the real one is [`CpArchiveLoader`].
pub trait ArchiveLoader {
    fn load(
        &mut self,
        day: &VerifiedDay,
    ) -> impl Future<Output = Result<LoadedDay, ArchiveLoadError>> + Send;
}

/// Loads the verified days in order; the first refusal stops the step.
pub async fn load_archive(
    loader: &mut impl ArchiveLoader,
    plan: &ArchivePlan,
) -> Result<Vec<LoadedDay>, ArchiveLoadError> {
    let mut loaded = Vec::with_capacity(plan.days.len());
    for day in &plan.days {
        loaded.push(loader.load(day).await?);
    }
    Ok(loaded)
}

/// `ledger_archive_load` under the `cp_restore` login the caller opened.
#[derive(Debug, Clone)]
pub struct CpArchiveLoader {
    pool: PgPool,
}

impl CpArchiveLoader {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

impl ArchiveLoader for CpArchiveLoader {
    async fn load(&mut self, day: &VerifiedDay) -> Result<LoadedDay, ArchiveLoadError> {
        let failed = |class| ArchiveLoadError::Load {
            day: day.day,
            class,
        };
        let row = sqlx::query!(
            "/*cp:restore_ledger_archive_load*/ SELECT inserted, skipped FROM public.ledger_archive_load($1,$2,$3)",
            day.object_key,
            &day.sha256[..],
            day.usage
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|error| failed(sqlx_error_class(&error)))?;
        let (Some(inserted), Some(skipped)) = (row.inserted, row.skipped) else {
            return Err(failed("ledger_archive_load_no_counts"));
        };
        Ok(LoadedDay {
            day: day.day,
            inserted,
            skipped,
        })
    }
}

#[cfg(test)]
#[path = "archive_load_tests.rs"]
mod tests;
