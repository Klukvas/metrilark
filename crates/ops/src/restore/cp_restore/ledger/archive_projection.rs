//! Bind the exact decoded loader inputs to each original daily object.
//! Only the authenticated worker seal decides which suffix is needed.
//! Keep digests, not the contents of all historical days, in memory.
use super::{
    ArchiveLoadError, ArchivePlan, DateTime, Manifest, NaiveDate, Utc, VerifiedDay,
    add_organization_totals, last_hour, sha256, verify_object,
};
use crate::backup::ledger::LedgerCopy;
use metrilark_storage::ledger_archive::S3LedgerArchive;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Debug)]
pub(crate) struct Projection(BTreeMap<NaiveDate, [u8; 32]>);

fn digest(day: &VerifiedDay) -> Result<[u8; 32], ArchiveLoadError> {
    let mut sha = Sha256::new().chain_update(b"metrilark-ledger-projection-v1\0");
    serde_json::to_writer(
        &mut sha,
        &(
            day.day,
            &day.object_key,
            day.sha256,
            day.usage_rows,
            day.adjustment_rows,
            &day.usage,
        ),
    )
    .map_err(|_| ArchiveLoadError::ObjectUnreadable(day.day))?;
    Ok(sha.finalize().into())
}

impl Projection {
    async fn checked(
        store: &S3LedgerArchive,
        copy: &LedgerCopy,
        day: NaiveDate,
        expected: &crate::backup::ledger::Day,
    ) -> Result<VerifiedDay, ArchiveLoadError> {
        let pair = Box::pin(store.original_day(day)).await?;
        let bytes = pair.done.bytes;
        let first = Manifest::decode(day, &bytes).ok_or(ArchiveLoadError::DoneUnreadable(day))?;
        if pair.done.version != expected.done_version
            || pair.object.version != expected.object_version
            || (bytes.len() as u64, sha256(&bytes)) != expected.done
            || (first.bytes as u64, first.sha256) != expected.object
            || first.done_at > copy.pin().point.finished_at
            || first.done_at.date_naive() <= day
        {
            return Err(ArchiveLoadError::DigestMismatch(day));
        }
        verify_object(day, first, &pair.object.bytes)
    }
    fn covers(&self, sealed: DateTime<Utc>) -> bool {
        // A partial UTC day needs that day's object. A backup beginning
        // tomorrow cannot attest that the rest of today was empty.
        self.0.first_key_value().is_some_and(|(first, _)| {
            sealed
                .checked_add_signed(chrono::Duration::hours(1))
                .is_some_and(|next| next.date_naive() >= *first)
        })
    }

    pub(crate) async fn plan(
        &self,
        store: &S3LedgerArchive,
        copy: &LedgerCopy,
        sealed: DateTime<Utc>,
    ) -> Result<Option<ArchivePlan>, ArchiveLoadError> {
        if !self.covers(sealed) {
            return Err(ArchiveLoadError::InventoryMismatch);
        }
        let count = self
            .0
            .keys()
            .filter(|day| last_hour(**day) > sealed)
            .count();
        let plan = self.suffix(store, copy, count).await?;
        if !self.matches(sealed, plan.as_ref()) {
            return Err(ArchiveLoadError::InventoryMismatch);
        }
        Ok(plan)
    }

    /// A replay can recover the materialized days without guessing the
    /// previous hour from the worker's already advanced ledger cursor.
    pub(crate) async fn suffix(
        &self,
        store: &S3LedgerArchive,
        copy: &LedgerCopy,
        count: usize,
    ) -> Result<Option<ArchivePlan>, ArchiveLoadError> {
        let start = self
            .0
            .len()
            .checked_sub(count)
            .ok_or(ArchiveLoadError::InventoryMismatch)?;
        if self.0.len() != copy.days().len() {
            return Err(ArchiveLoadError::InventoryMismatch);
        }
        let mut days = Vec::new();
        let mut totals = BTreeMap::new();
        for (&day, expected) in copy.days().iter().skip(start) {
            let verified = Self::checked(store, copy, day, expected).await?;
            if self.0.get(&day) != Some(&digest(&verified)?) {
                return Err(ArchiveLoadError::InventoryMismatch);
            }
            add_organization_totals(&mut totals, &verified)?;
            days.push(verified);
        }
        Ok((!days.is_empty()).then_some(ArchivePlan { days, totals }))
    }

    pub(crate) async fn read(
        store: &S3LedgerArchive,
        copy: &LedgerCopy,
    ) -> Result<Self, ArchiveLoadError> {
        let mut entries = BTreeMap::new();
        for (&day, expected) in copy.days() {
            let verified = Self::checked(store, copy, day, expected).await?;
            entries.insert(day, digest(&verified)?);
        }
        Ok(Self(entries))
    }

    pub(crate) fn matches(&self, sealed: DateTime<Utc>, plan: Option<&ArchivePlan>) -> bool {
        if !self.covers(sealed) {
            return false;
        }
        let mut expected = self.0.iter().filter(|(day, _)| last_hour(**day) > sealed);
        let Some(plan) = plan else {
            return expected.next().is_none();
        };
        if plan.days.is_empty() {
            return false;
        }
        let mut totals = BTreeMap::new();
        for day in &plan.days {
            let Some((date, pin)) = expected.next() else {
                return false;
            };
            if day.day != *date
                || digest(day).as_ref().ok() != Some(pin)
                || add_organization_totals(&mut totals, day).is_err()
            {
                return false;
            }
        }
        expected.next().is_none() && totals == plan.totals
    }
}

#[cfg(test)]
#[path = "archive_projection_tests.rs"]
mod tests;
