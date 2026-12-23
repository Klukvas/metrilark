//! Bind the worker's one-shot completion to an already registered ledger
//! start. No user-provided plan, directory, dates or serialized response.
use super::{
    CLOSED, DateTime, ManifestHistory, ManifestSink, ManifestWriteError, PgPool, RestoreReader,
    StartManifest, Store, Utc, done_key, original, read_cursors, sha256, start_key, validate_start,
};
use crate::backup::manifest::Cursors;
use metrilark_metering::archive::handoff::{self, Completion, Peer, Target};
use std::time::Duration;
use tokio::{net::UnixListener, process::Child, time::timeout};

/// The supervisor supplies a private listener and its own freshly spawned
/// child. Configure kill_on_drop on that child before spawning. The writer
/// must connect itself, not inherit a stream opened by the supervisor.
#[derive(Debug)]
pub struct ArchiveWorker {
    pub listener: UnixListener,
    pub child: Child,
    pub uid: u32,
}

/// Private fields prevent constructing evidence from a raw protocol reply.
#[derive(Debug)]
pub struct ScheduledLedger {
    pub(super) completion: Completion,
    generation: i32,
    pub(super) installation: Option<supervision::Installation>,
}

impl ScheduledLedger {
    pub fn from_day(&self) -> chrono::NaiveDate {
        self.completion.from_day()
    }
    pub fn through_day(&self) -> chrono::NaiveDate {
        self.completion.through_day()
    }
    pub fn sealed_until(&self) -> DateTime<Utc> {
        self.completion.target().sealed_until
    }
    pub(super) fn check(&self, start: &[u8], cursors: &Cursors) -> Result<(), ManifestWriteError> {
        if let Some(installation) = &self.installation {
            installation.check()?;
        }
        if self.generation != cursors.journal.meta.generation
            || self.completion.target() != &target(start, cursors)?
        {
            return Err(CLOSED);
        }
        Ok(())
    }
}

fn target(start: &[u8], read: &Cursors) -> Result<Target, ManifestWriteError> {
    let ledger = read.ledger_cursor.as_ref().ok_or(CLOSED)?;
    let meta = &read.journal.meta;
    let cursor = &read.journal.cursor;
    let key = (meta.dataset_id, meta.activation_id, meta.epoch);
    if meta.generation < 1
        || key != (cursor.dataset_id, cursor.activation_id, cursor.epoch)
        || key != (ledger.dataset_id, ledger.activation_id, ledger.epoch)
        || read
            .journal
            .ledger_position
            .as_ref()
            .is_some_and(|m| key != (m.dataset_id, m.activation_id, m.epoch))
    {
        return Err(CLOSED);
    }
    Ok(Target {
        start_sha256: sha256(start),
        dataset: meta.dataset_id,
        activation: meta.activation_id,
        epoch: meta.epoch,
        sealed_until: ledger.sealed_until.ok_or(CLOSED)?,
    })
}

pub(super) async fn pending(
    evidence: &(impl ManifestHistory + ManifestSink),
    start: &StartManifest,
) -> Result<Vec<u8>, ManifestWriteError> {
    validate_start(start)?;
    if start.store != Store::Ledger || start.started_at > Utc::now() {
        return Err(ManifestWriteError::Arguments);
    }
    let id = &start.backup_id;
    let initial = serde_json::to_vec(start).map_err(|_| CLOSED)?;
    if original(evidence, start_key(Store::Ledger, id))
        .await
        .map_err(|_| CLOSED)?
        != initial
    {
        return Err(CLOSED);
    }
    let key = done_key(Store::Ledger, id);
    if evidence.first_version(&key).await?.is_some() || evidence.current(&key).await?.is_some() {
        return Err(ManifestWriteError::AlreadyWritten);
    }
    Ok(initial)
}

async fn exchange(
    worker: &mut ArchiveWorker,
    target: Target,
) -> Result<Completion, ManifestWriteError> {
    let peer = Peer {
        uid: worker.uid,
        pid: worker.child.id().ok_or(CLOSED)?,
    };
    let socket = tokio::select! {
        biased;
        _=worker.child.wait()=>return Err(CLOSED),
        result=worker.listener.accept()=>result.map_err(|_|CLOSED)?.0,
    };
    let completion = handoff::request(socket, peer, target)
        .await
        .map_err(|_| CLOSED)?;
    if !worker.child.wait().await.map_err(|_| CLOSED)?.success() {
        return Err(CLOSED);
    }
    Ok(completion)
}

#[path = "ledger_supervision.rs"]
pub mod supervision;

async fn bound(
    evidence: &(impl ManifestHistory + ManifestSink),
    restore: &RestoreReader,
    journal: &PgPool,
    start: &StartManifest,
    transfer: impl AsyncFnOnce(Target) -> Result<Completion, ManifestWriteError>,
) -> Result<ScheduledLedger, ManifestWriteError> {
    let work = async {
        let initial = pending(evidence, start).await?;
        let before = read_cursors(restore, journal).await?;
        let completion = transfer(target(&initial, &before)?).await?;
        let run = ScheduledLedger {
            completion,
            generation: before.journal.meta.generation,
            installation: None,
        };
        let current = pending(evidence, start).await?;
        let after = read_cursors(restore, journal).await?;
        run.check(&current, &after)?;
        Ok(run)
    };
    timeout(Duration::from_secs(330), work)
        .await
        .unwrap_or(Err(CLOSED))
}

/// No manifest is published during collection. Even a complete reply is
/// insufficient after a failed child exit, a changed source or a lost start.
pub async fn collect_scheduled_ledger(
    evidence: &(impl ManifestHistory + ManifestSink),
    restore: &RestoreReader,
    journal: &PgPool,
    start: &StartManifest,
    mut worker: ArchiveWorker,
) -> Result<ScheduledLedger, ManifestWriteError> {
    let result = bound(evidence, restore, journal, start, async |target| {
        exchange(&mut worker, target).await
    })
    .await;
    if result.is_err() && worker.child.id().is_some() {
        let _ = worker.child.kill().await;
    }
    result
}
