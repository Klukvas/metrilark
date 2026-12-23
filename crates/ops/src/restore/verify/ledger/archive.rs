//! Compare every sealed usage row, at the archive writer's full primary key.
//! Credits and adjustments are separate records and do not rewrite sealed usage.
use super::{LedgerSnapshot, Outcome, archive_manifest, failed, unavailable};
use crate::restore::cp_restore::ledger::archive_load::{ArchiveLoadError, VerifiedDay, verify_day};
use crate::restore::cp_restore::ledger::archive_record::Usage;
use chrono::NaiveDate;
use metrilark_metering::archive::{ArchiveStore, done_key, object_key};
use metrilark_storage::ledger_archive::S3LedgerArchive;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

type Rows = BTreeMap<Usage, i64>;

fn add(
    rows: &mut Rows,
    record: &Value,
    scope: &LedgerSnapshot,
    day: Option<NaiveDate>,
) -> Result<(), Outcome> {
    let bad = || unavailable("ledger_archive_row_unreadable");
    let (row, units) = Usage::parse(record).ok_or_else(bad)?;
    let date = row.hour_utc.date_naive();
    if date < scope.archive_from
        || date > scope.archive_through
        || day.is_some_and(|d| d != date)
        || rows.insert(row, units).is_some()
    {
        return Err(bad());
    }
    Ok(())
}

pub(super) fn compare(snapshot: &LedgerSnapshot, days: &[VerifiedDay]) -> Result<(), Outcome> {
    let mut sealed = Rows::new();
    let mut archived = Rows::new();
    let mut seen = BTreeSet::new();
    let missing = || unavailable("ledger_archive_incomplete");
    for day in days {
        if day.day < snapshot.archive_from
            || day.day > snapshot.archive_through
            || !seen.insert(day.day)
            || day.object_key != object_key(day.day)
        {
            return Err(missing());
        }
        let pinned = snapshot.archive_digests.get(&day.day).ok_or_else(missing)?;
        if *pinned != day.sha256 {
            return Err(failed(
                "ledger_archive_digest_mismatch",
                json!({"day":day.day}),
            ));
        }
        let usage = day
            .usage
            .as_array()
            .filter(|rows| rows.len() == day.usage_rows)
            .ok_or_else(missing)?;
        for row in usage {
            add(&mut archived, row, snapshot, Some(day.day))?;
        }
    }
    let expected = (snapshot.archive_through - snapshot.archive_from).num_days() + 1;
    if expected <= 0
        || i64::try_from(seen.len()) != Ok(expected)
        || seen.len() != snapshot.archive_digests.len()
    {
        return Err(missing());
    }
    for row in &snapshot.sealed_usage {
        add(&mut sealed, row, snapshot, None)?;
    }
    if sealed != archived {
        return Err(failed(
            "ledger_archive_mismatch",
            json!({
                "archive_rows": archived.len(), "sealed_rows": sealed.len(),
            }),
        ));
    }
    Ok(())
}

/// Iterate the trusted inventory so a missing .done never narrows the check.
pub(super) async fn read(
    store: &S3LedgerArchive,
    snapshot: &LedgerSnapshot,
) -> Result<Vec<VerifiedDay>, Outcome> {
    let mut days = Vec::new();
    let expected = (snapshot.archive_through - snapshot.archive_from).num_days() + 1;
    let pins = &snapshot.archive_digests;
    if i64::try_from(pins.len()) != Ok(expected)
        || pins.keys().next() != Some(&snapshot.archive_from)
        || pins.keys().next_back() != Some(&snapshot.archive_through)
    {
        return Err(unavailable("ledger_archive_incomplete"));
    }
    let first =
        archive_manifest::read(store, snapshot.archive_from, snapshot.archive_through).await?;
    for (day, manifest) in first {
        let done = store
            .get(&done_key(day))
            .await
            .map_err(|error| unavailable(error.code()))?
            .ok_or_else(|| unavailable("ledger_archive_done_missing"))?;
        manifest.check(day, snapshot.archive_digests.get(&day), &done)?;
        let body = store
            .get(&object_key(day))
            .await
            .map_err(|error| unavailable(error.code()))?
            .ok_or_else(|| unavailable("ledger_archive_object_missing"))?;
        let verified = verify_day(day, &done, &body).map_err(|error| match error {
            ArchiveLoadError::DigestMismatch(_) => {
                failed("ledger_archive_digest_mismatch", json!({"day":day}))
            }
            _ => unavailable("ledger_archive_unreadable"),
        })?;
        days.push(verified);
    }
    Ok(days)
}
