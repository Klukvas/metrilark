//! Writing the two manifest objects. Both are written once: a repeat of
//! `start` with the same bytes is accepted, anything else on a taken key is
//! refused, so an earlier manifest is never replaced.
use super::manifest::{
    Cursors, DoneManifest, ObjectEntry, StartManifest, Store, check_details, done_key, sha256_hex,
    start_key, valid_backup_id,
};
use crate::restore::cp_restore::{RestoreReadError, RestoreReader};
use crate::restore::journal::cursors::{self, JournalReadError};
use chrono::{DateTime, Utc};
use metrilark_storage::backup_store::{BackupSource, BucketError, ManifestSink, ObjectDigest};
use serde_json::Value;
use sqlx::PgPool;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ManifestWriteError {
    #[error("manifest_arguments_invalid")]
    Arguments,
    #[error("manifest_start_missing")]
    StartMissing,
    #[error("manifest_start_unreadable")]
    StartUnreadable,
    #[error("manifest_already_written")]
    AlreadyWritten,
    #[error("manifest_ledger_archive_unconfirmed")]
    Unconfirmed,
    #[error("manifest_no_objects")]
    NoObjects,
    #[error(transparent)]
    Bucket(#[from] BucketError),
    #[error(transparent)]
    ControlPlane(#[from] RestoreReadError),
    #[error(transparent)]
    Journal(#[from] JournalReadError),
}

impl ManifestWriteError {
    pub fn code(&self) -> &'static str {
        match self {
            ManifestWriteError::Arguments => "manifest_arguments_invalid",
            ManifestWriteError::StartMissing => "manifest_start_missing",
            ManifestWriteError::StartUnreadable => "manifest_start_unreadable",
            ManifestWriteError::AlreadyWritten => "manifest_already_written",
            ManifestWriteError::Unconfirmed => "manifest_ledger_archive_unconfirmed",
            ManifestWriteError::NoObjects => "manifest_no_objects",
            ManifestWriteError::Bucket(error) => error.code(),
            ManifestWriteError::ControlPlane(error) => error.0,
            ManifestWriteError::Journal(error) => error.0,
        }
    }
}

/// `start`: before the copy. A repeat with the same bytes is accepted.
pub async fn write_start(
    evidence: &dyn ManifestSink,
    start: &StartManifest,
) -> Result<(), ManifestWriteError> {
    validate_start(start)?;
    let body = serde_json::to_vec(start).map_err(|_| ManifestWriteError::Arguments)?;
    put_once(
        evidence,
        &start_key(start.store, &start.backup_id),
        body,
        true,
        None,
    )
    .await
}

pub(super) fn validate_start(start: &StartManifest) -> Result<(), ManifestWriteError> {
    let hex = |value: &str| {
        (7..=40).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_hexdigit())
    };
    if !valid_backup_id(&start.backup_id)
        || start.tool.trim().is_empty()
        || start.tool_version.trim().is_empty()
        || !hex(&start.app_git_sha)
    {
        return Err(ManifestWriteError::Arguments);
    }
    Ok(())
}

/// What `done` needs besides the buckets and the cursors.
#[derive(Debug, Clone)]
pub struct DoneRequest {
    pub store: Store,
    pub backup_id: String,
    pub objects_prefix: String,
    pub details: Value,
    pub now: DateTime<Utc>,
}

/// The cursors at the time of the copy: `cp_restore` and journal `failover`.
pub async fn read_cursors(
    restore: &RestoreReader,
    journal: &PgPool,
) -> Result<Cursors, ManifestWriteError> {
    Ok(Cursors {
        journal: cursors::snapshot(journal).await?,
        ledger_cursor: restore.ledger_cursor().await?,
        registry: restore.registry_maximums().await?,
    })
}

/// `done`: after the copy. Needs the copy's `start`, hashes every object
/// under the prefix and writes `.done.json` once.
pub async fn write_done(
    evidence: &dyn ManifestSink,
    source: &dyn BackupSource,
    cursors: Cursors,
    request: &DoneRequest,
) -> Result<DoneManifest, ManifestWriteError> {
    if !valid_backup_id(&request.backup_id)
        || !check_details(request.store, &request.details)
        || (request.store == Store::Ledger && super::ledger::claims_range(&request.details))
    {
        return Err(ManifestWriteError::Arguments);
    }
    let start = read_start(evidence, request).await?;
    let objects: Vec<ObjectEntry> = source
        .digests(&request.objects_prefix)
        .await?
        .into_iter()
        .map(entry)
        .collect();
    finish(
        evidence,
        start,
        objects,
        cursors,
        request.details.clone(),
        request.now,
        None,
    )
    .await
}

async fn finish(
    evidence: &dyn ManifestSink,
    start: StartManifest,
    objects: Vec<ObjectEntry>,
    cursors: Cursors,
    details: Value,
    now: DateTime<Utc>,
    installation: Option<&supervision::Installation>,
) -> Result<DoneManifest, ManifestWriteError> {
    if objects.is_empty() {
        return Err(ManifestWriteError::NoObjects);
    }
    let expires_at = now
        .checked_add_signed(start.store.lifetime())
        .ok_or(ManifestWriteError::Arguments)?;
    let done = DoneManifest {
        start,
        finished_at: now,
        expires_at,
        details,
        cursors,
        objects,
        salt_excluded: true,
    };
    if done.start.store == Store::Ledger && super::ledger::claims_range(&done.details) {
        super::ledger::validate(&done).map_err(|_| ManifestWriteError::Arguments)?;
    }
    let body = serde_json::to_vec(&done).map_err(|_| ManifestWriteError::Arguments)?;
    put_once(
        evidence,
        &done_key(done.start.store, &done.start.backup_id),
        body,
        false,
        installation,
    )
    .await?;
    Ok(done)
}

async fn read_start(
    evidence: &dyn ManifestSink,
    request: &DoneRequest,
) -> Result<StartManifest, ManifestWriteError> {
    let body = evidence
        .get(&start_key(request.store, &request.backup_id))
        .await?
        .ok_or(ManifestWriteError::StartMissing)?;
    let start: StartManifest =
        serde_json::from_slice(&body).map_err(|_| ManifestWriteError::StartUnreadable)?;
    if start.store != request.store || start.backup_id != request.backup_id {
        return Err(ManifestWriteError::StartUnreadable);
    }
    Ok(start)
}

/// Reads first: Garage does not honour `If-None-Match`, and a manifest is
/// never replaced. Only `start` accepts a repeat of its own bytes.
async fn put_once(
    evidence: &dyn ManifestSink,
    key: &str,
    body: Vec<u8>,
    repeat_allowed: bool,
    installation: Option<&supervision::Installation>,
) -> Result<(), ManifestWriteError> {
    if let Some(stored) = evidence.get(key).await? {
        return if repeat_allowed && stored == body {
            Ok(())
        } else {
            Err(ManifestWriteError::AlreadyWritten)
        };
    }
    // The last remote GET can outlive the registration. Do not send a
    // completion from a replaced program or a superseded installation.
    if let Some(installation) = installation {
        installation.check()?;
    }
    match evidence.put_new(key, body).await {
        Err(BucketError::Precondition) => Err(ManifestWriteError::AlreadyWritten),
        other => other.map_err(Into::into),
    }
}

fn entry(digest: ObjectDigest) -> ObjectEntry {
    ObjectEntry {
        key: digest.key,
        version_id: digest.version_id,
        size: digest.size,
        sha256: sha256_hex(&digest.sha256),
    }
}

#[path = "ledger_publish.rs"]
mod ledger_publish;
pub use ledger_publish::{
    ArchiveWorker, ScheduledLedger, collect_scheduled_ledger, confirm_ledger_publication,
    supervision, write_scheduled_ledger,
};

#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;
