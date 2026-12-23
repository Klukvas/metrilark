//! A range-bearing ledger manifest can only be produced from a completed
//! scheduled run. The backup process owns the cursor and evidence readers.
//! Neither preview dates nor the surviving prefix define its contents.
use super::{
    DateTime, DoneManifest, ManifestSink, ManifestWriteError, ObjectEntry, PgPool, RestoreReader,
    StartManifest, Store, Utc, done_key, finish, read_cursors, sha256_hex, start_key,
    validate_start,
};
use crate::{
    backup::ledger::original,
    restore::cp_restore::ledger::{archive_load::verify_day, archive_record::Manifest, sha256},
};
use metrilark_metering::archive::{done_key as day_key, object_key};
use metrilark_storage::{backup_store::ManifestHistory, ledger_archive::S3LedgerArchive};

const CLOSED: ManifestWriteError = ManifestWriteError::Unconfirmed;

#[path = "ledger_handoff.rs"]
mod handoff;
pub use handoff::{ArchiveWorker, ScheduledLedger, collect_scheduled_ledger, supervision};

async fn inspect(
    archive: &S3LedgerArchive,
    from: chrono::NaiveDate,
    through: chrono::NaiveDate,
    observed: DateTime<Utc>,
) -> Result<Vec<ObjectEntry>, ManifestWriteError> {
    let mut objects = Vec::new();
    for day in from.iter_days().take_while(|d| *d <= through) {
        let pair = archive.original_day(day).await.map_err(|_| CLOSED)?;
        let marker = Manifest::decode(day, &pair.done.bytes).ok_or(CLOSED)?;
        if marker.done_at.date_naive() <= day || marker.done_at > observed {
            return Err(CLOSED);
        }
        let verified = verify_day(day, &pair.done.bytes, &pair.object.bytes).map_err(|_| CLOSED)?;
        objects.push(ObjectEntry {
            key: object_key(day),
            version_id: Some(pair.object.version),
            size: pair.object.bytes.len() as u64,
            sha256: sha256_hex(&verified.sha256),
        });
        objects.push(ObjectEntry {
            key: day_key(day),
            version_id: Some(pair.done.version),
            size: pair.done.bytes.len() as u64,
            sha256: sha256_hex(&sha256(&pair.done.bytes)),
        });
    }
    objects.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(objects)
}

/// The start document must already exist before the writer starts.
/// No database transaction spans object reads. An uncertain PUT remains
/// uncertain: the caller must inspect the original, never overwrite it.
pub async fn write_scheduled_ledger(
    evidence: &(impl ManifestHistory + ManifestSink),
    archive: &S3LedgerArchive,
    restore: &RestoreReader,
    journal: &PgPool,
    start: &StartManifest,
    run: &ScheduledLedger,
) -> Result<DoneManifest, ManifestWriteError> {
    let initial = handoff::pending(evidence, start).await?;
    let id = &start.backup_id;
    let key = done_key(Store::Ledger, id);
    if start.started_at > run.completion.as_of() || run.completion.as_of() > Utc::now() {
        return Err(CLOSED);
    }
    let before = read_cursors(restore, journal).await?;
    run.check(&initial, &before)?;
    let scan = || {
        inspect(
            archive,
            run.from_day(),
            run.through_day(),
            run.completion.as_of(),
        )
    };
    let objects = scan().await?;
    // Detect drift during the first pass, including the first day
    // changing while the last day was being inspected.
    if objects != scan().await? {
        return Err(CLOSED);
    }
    let current = handoff::pending(evidence, start).await?;
    let cursors = read_cursors(restore, journal).await?;
    run.check(&current, &cursors)?;
    let now = Utc::now();
    if now < run.completion.as_of() {
        return Err(CLOSED);
    }
    let details =
        serde_json::json!({"archive_from":run.from_day(),"archive_through":run.through_day()});
    let done = finish(
        evidence,
        start.clone(),
        objects,
        cursors,
        details,
        now,
        run.installation.as_ref(),
    )
    .await?;
    if original(evidence, key).await.map_err(|_| CLOSED)?
        != serde_json::to_vec(&done).map_err(|_| CLOSED)?
        || original(evidence, start_key(Store::Ledger, id))
            .await
            .map_err(|_| CLOSED)?
            != initial
    {
        return Err(CLOSED);
    }
    if let Some(installation) = &run.installation {
        installation.check()?;
    }
    Ok(done)
}

/// Read back one uncertain PUT after the original publisher disappeared.
/// Never consult the latest catalog winner, start another job or write a
/// replacement. The returned digest identifies existing evidence only. It
/// cannot stand in for the missing worker completion or a restore selection.
pub async fn confirm_ledger_publication(
    evidence: &(impl ManifestHistory + ManifestSink),
    archive: &S3LedgerArchive,
    start: &StartManifest,
) -> Result<[u8; 32], ManifestWriteError> {
    validate_start(start)?;
    if start.store != Store::Ledger {
        return Err(ManifestWriteError::Arguments);
    }
    let id = &start.backup_id;
    let initial = serde_json::to_vec(start).map_err(|_| CLOSED)?;
    let check_start = async || {
        if original(evidence, start_key(Store::Ledger, id))
            .await
            .map_err(|_| CLOSED)?
            != initial
        {
            return Err(CLOSED);
        }
        Ok(())
    };
    let read = || original(evidence, done_key(Store::Ledger, id));
    check_start().await?;
    let bytes = read().await.map_err(|_| CLOSED)?;
    let done: DoneManifest = serde_json::from_slice(&bytes).map_err(|_| CLOSED)?;
    let now = Utc::now();
    if &done.start != start
        || done.finished_at > now
        || done.expires_at <= now
        || done.objects.len() != 2 * metrilark_metering::archive::BACKFILL_DAYS as usize
        || serde_json::to_vec(&done).map_err(|_| CLOSED)? != bytes
    {
        return Err(CLOSED);
    }
    let days = crate::backup::ledger::validate(&done).map_err(|_| CLOSED)?;
    let from = *days.keys().next().ok_or(CLOSED)?;
    let through = *days.keys().next_back().ok_or(CLOSED)?;
    for _ in 0..2 {
        if inspect(archive, from, through, done.finished_at).await? != done.objects {
            return Err(CLOSED);
        }
    }
    check_start().await?;
    if read().await.map_err(|_| CLOSED)? != bytes || done.expires_at <= Utc::now() {
        return Err(CLOSED);
    }
    Ok(sha256(&bytes))
}
