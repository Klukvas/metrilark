//! The daily `ledger/` archive (ADR-0008 п. 7, metering.md «Архив `ledger/`»,
//! 4-07 S9): sealed hours and adjustments of one UTC day, only UUIDs and
//! counters, in the evidence bucket at the second provider. Restore step 9
//! loads it with `ledger_archive_load` when it is newer than the restored
//! ledger (4-07 S16), after checking the sha256 of the first `.done`.
//!
//! The store is a trait: the S3 client lives in `metrilark-storage`, the
//! worker wires both.

#[cfg(unix)]
pub mod handoff;
mod lock;
#[cfg(test)]
mod tests;
mod writer;

pub use lock::{LockReport, extend_locks};
pub use writer::{ArchiveDayOutcome, ArchiveError, ArchiveRun, BACKFILL_DAYS, LedgerArchiveWriter};

use chrono::{DateTime, NaiveDate, Utc};
use std::future::Future;
use std::pin::Pin;
use thiserror::Error;

/// The `format` of every object and `.done`; restore step 9 refuses others.
pub const ARCHIVE_FORMAT: &str = "metrilark.ledger_archive.v1";

/// Every archive key starts here; the store refuses any other key.
pub const ARCHIVE_PREFIX: &str = "ledger/";

/// A failure of the evidence store, by kind; the message never carries keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum StoreError {
    #[error("ledger_archive_store_auth")]
    Auth,
    #[error("ledger_archive_store_unreachable")]
    Unreachable,
    #[error("ledger_archive_store_outcome_unknown")]
    OutcomeUnknown,
    #[error("ledger_archive_store_rejected")]
    Rejected,
    /// The key already holds an object (`If-None-Match: *`).
    #[error("ledger_archive_store_precondition")]
    Precondition,
}

impl StoreError {
    pub fn code(self) -> &'static str {
        match self {
            StoreError::Auth => "ledger_archive_store_auth",
            StoreError::Unreachable => "ledger_archive_store_unreachable",
            StoreError::OutcomeUnknown => "ledger_archive_store_outcome_unknown",
            StoreError::Rejected => "ledger_archive_store_rejected",
            StoreError::Precondition => "ledger_archive_store_precondition",
        }
    }
}

pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// How archive objects are locked; mirrors the worker configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockPolicy {
    /// COMPLIANCE retention of `lock_days`; extended when shorter than
    /// `extend_below_days`.
    Compliance {
        lock_days: u32,
        extend_below_days: u32,
    },
    /// No Object Lock in the store (Garage): nothing is locked or extended,
    /// the metric shows the configured value.
    Substitute { lock_seconds: u64 },
}

impl LockPolicy {
    /// The retention of an object written or extended at `now`.
    pub fn retain_until(self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        match self {
            LockPolicy::Compliance { lock_days, .. } => {
                now.checked_add_signed(chrono::Duration::days(i64::from(lock_days)))
            }
            LockPolicy::Substitute { .. } => None,
        }
    }
}

/// The evidence bucket as the archive needs it. Writes never replace an
/// object; nothing here deletes.
pub trait ArchiveStore: Send + Sync {
    /// The object's bytes, or `None` when the key is free.
    fn get<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<Vec<u8>>>;
    /// PUT with `If-None-Match: *` and, when given, a COMPLIANCE retention.
    fn put_new<'a>(
        &'a self,
        key: &'a str,
        body: Vec<u8>,
        retain_until: Option<DateTime<Utc>>,
    ) -> StoreFuture<'a, ()>;
    /// Every key under [`ARCHIVE_PREFIX`].
    fn list(&self) -> StoreFuture<'_, Vec<String>>;
    /// The current retention of the object, `None` when it has none.
    fn retain_until<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<DateTime<Utc>>>;
    /// Raises the COMPLIANCE retention of the object to `until`.
    fn extend<'a>(&'a self, key: &'a str, until: DateTime<Utc>) -> StoreFuture<'a, ()>;
}

/// `ledger/{day}.json`: the day's sealed hours and adjustments.
pub fn object_key(day: NaiveDate) -> String {
    format!("{ARCHIVE_PREFIX}{}.json", day.format("%Y-%m-%d"))
}

/// `ledger/{day}.done.json`: written after the object, with its sha256.
pub fn done_key(day: NaiveDate) -> String {
    format!("{ARCHIVE_PREFIX}{}.done.json", day.format("%Y-%m-%d"))
}

/// The day of a `.done` key, if it is one.
pub fn done_day(key: &str) -> Option<NaiveDate> {
    let day = key
        .strip_prefix(ARCHIVE_PREFIX)?
        .strip_suffix(".done.json")?;
    NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()
}
