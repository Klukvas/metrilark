//! The registered pair used at step seven must also authorize the
//! post-replay archive and hourly records. Never retain a host lock over
//! a worker call or an object store read.
use super::{
    ArchivePlan, CLOSED, Endpoint, Failover, FailoverError, LedgerCopy, LiveCheckpoint, Locked,
    REFUSED, Stage, Uuid, archive, copy, progress,
};
use crate::{
    fencing::node::SshNodes,
    host::cut_store::{
        Stored,
        selection::{
            Retained,
            wire::{ReadbackPin, RemoteRead},
        },
    },
    restore::core::host_record::Slot,
};

#[derive(Clone, Copy)]
pub(super) struct Pair<'a> {
    proof: Proof<'a>,
    pub endpoint: Endpoint<'a>,
    pub id: Uuid,
}

#[derive(Clone, Copy)]
enum Proof<'a> {
    Initial(&'a Stored<'a>, &'a Retained),
    Collect(&'a copy::Collection, &'a RemoteRead<'a>),
    Restart(&'a copy::Restart, &'a RemoteRead<'a>),
}

impl<'a> Pair<'a> {
    pub(super) fn copy(self) -> &'a LedgerCopy {
        match self.proof {
            Proof::Initial(_, choice) => choice.copy(),
            Proof::Collect(_, read) | Proof::Restart(_, read) => read.copy(),
        }
    }

    fn binding(self) -> Result<[u8; 32], FailoverError> {
        match self.proof {
            Proof::Initial(_, choice) => choice.binding(self.id),
            Proof::Collect(_, read) | Proof::Restart(_, read) => read.binding(self.id),
        }
        .map_err(|_| CLOSED)
    }

    pub(super) fn initial_pin(self) -> Result<ReadbackPin, FailoverError> {
        let Proof::Initial(stored, _) = self.proof else {
            return Err(REFUSED);
        };
        stored.readback_pin().map_err(|_| REFUSED)
    }

    pub(super) fn check_pin(self, expected: Option<ReadbackPin>) -> Result<(), FailoverError> {
        let actual = match self.proof {
            Proof::Initial(..) => self.initial_pin()?,
            Proof::Collect(anchor, _) => anchor.pin(),
            Proof::Restart(anchor, _) => anchor.pin,
        };
        if expected != Some(actual) {
            return Err(REFUSED);
        }
        Ok(())
    }

    pub fn new(stored: &'a Stored<'a>, nodes: &'a SshNodes) -> Result<Self, FailoverError> {
        let id = stored.proof().header.operation;
        let chosen = stored.registered_ledger().ok_or(REFUSED)?;
        stored
            .ledger_binding()
            .map_err(|_| CLOSED)?
            .ok_or(REFUSED)?;
        Ok(Self {
            proof: Proof::Initial(stored, chosen),
            id,
            endpoint: Endpoint::Remote(nodes, Slot::A),
        })
    }
}

pub(super) fn check(locked: &Locked, pair: Option<Pair<'_>>) -> Result<(), FailoverError> {
    match (locked.registered_cut, pair) {
        (None, None) => Ok(()),
        (Some(cut), Some(p))
            if locked.operation_id == p.id
                && locked.live_ledger == Some(p.binding()?)
                && match p.proof {
                    Proof::Initial(stored, _) => {
                        locked.pause == stored.proof().header.pause
                            && locked.live_volume == Some(stored.proof().header.volume)
                            && cut == stored.manifest().sha256()
                    }
                    Proof::Collect(anchor, _) => cut == anchor.cut,
                    Proof::Restart(anchor, _) => cut == anchor.cut,
                } =>
        {
            Ok(())
        }
        _ => Err(REFUSED),
    }
}

pub(super) async fn commit(
    mut locked: Locked,
    pair: Option<Pair<'_>>,
) -> Result<(), FailoverError> {
    check(&locked, pair)?;
    match pair {
        Some(p) => {
            let locks = match p.proof {
                Proof::Initial(stored, _) => Box::pin(stored.lock_step(p.endpoint)).await,
                Proof::Collect(anchor, read) => {
                    Box::pin(anchor.confirm(&mut locked)).await?;
                    Box::pin(read.lock_comparison(p.id, anchor.pin(), anchor.cut)).await
                }
                Proof::Restart(anchor, read) => {
                    if copy::restart(&mut locked).await? != *anchor {
                        return Err(REFUSED);
                    }
                    Box::pin(read.lock_comparison(p.id, anchor.pin, anchor.cut)).await
                }
            }
            .map_err(|_| CLOSED)?;
            Box::pin(super::super::guard::held(locks, None, async move |_| {
                if let Proof::Collect(anchor, _) = p.proof {
                    Box::pin(anchor.confirm(&mut locked)).await?;
                }
                Ok((locked, ()))
            }))
            .await
        }
        None => {
            locked.tx.commit().await?;
            Ok(())
        }
    }
}

impl Failover {
    /// The caller cannot select a backup by id or detach the choice from the cut.
    pub async fn pin_registered_archive(
        &self,
        stored: &Stored<'_>,
        nodes: &SshNodes,
    ) -> Result<(), FailoverError> {
        let pair = Pair::new(stored, nodes)?;
        let Proof::Initial(_, chosen) = pair.proof else {
            return Err(REFUSED);
        };
        Box::pin(self.pin_archive(pair.id, chosen, Some(pair))).await
    }

    /// Verify the manifest and all pinned object versions between two fresh checks of both installations.
    pub async fn reopen_registered_archive(
        &self,
        stored: &Stored<'_>,
        nodes: &SshNodes,
        evidence: &(
             impl metrilark_storage::backup_store::ManifestHistory
             + metrilark_storage::backup_store::ManifestSink
         ),
        versions: &dyn metrilark_storage::backup_store::VersionedSource,
    ) -> Result<LedgerCopy, FailoverError> {
        let pair = Pair::new(stored, nodes)?;
        Box::pin(self.reopen_archive(
            pair.id,
            evidence,
            chrono::Utc::now(),
            Some(versions),
            Some(pair),
        ))
        .await
    }

    /// Request the existing registered service only after the CP reservation.
    pub async fn collect_registered_hours(
        &self,
        stored: &Stored<'_>,
        nodes: &SshNodes,
        plan: Option<&ArchivePlan>,
    ) -> Result<LiveCheckpoint, FailoverError> {
        let pair = Pair::new(stored, nodes)?;
        Box::pin(self.collect_hours(pair.id, plan, pair.copy(), pair.endpoint, Some(pair))).await
    }

    /// Collect exactly once using the pinned archive. Only the independent
    /// comparison can return a verdict on this evidence.
    pub async fn collect_pinned_hours(
        &self,
        id: Uuid,
        sources: &super::super::RegisteredArchive<
            '_,
            impl metrilark_storage::backup_store::ManifestHistory
            + metrilark_storage::backup_store::ManifestSink,
        >,
    ) -> Result<(), FailoverError> {
        if self.pool.connect_options().get_username() != "cp_failover" {
            return Err(REFUSED);
        }
        let mut locked = Box::pin(Locked::read_locked(self, id, false, true)).await?;
        let anchor = Box::pin(copy::Collection::new(&mut locked)).await?;
        let expected = locked.live_ledger.ok_or(REFUSED)?;
        let opened = locked.opened.ok_or(REFUSED)?;
        let count = archive::replay_length(&mut locked.tx, opened).await?;
        locked.tx.rollback().await?;
        let read = Box::pin(RemoteRead::open(
            sources.nodes,
            id,
            Some(expected),
            sources.evidence,
            sources.versions,
            sources.archive,
        ))
        .await
        .map_err(|_| CLOSED)?;
        let plan = Box::pin(read.replay_suffix(sources.archive, count))
            .await
            .map_err(|_| CLOSED)?;
        let pair = Pair {
            proof: Proof::Collect(&anchor, &read),
            endpoint: Endpoint::Remote(sources.nodes, Slot::A),
            id,
        };
        Box::pin(self.collect_hours(id, plan.as_ref(), pair.copy(), pair.endpoint, Some(pair)))
            .await?;
        Ok(())
    }

    /// Compare only a completed pair. The original plan is reconstructed
    /// from the pinned archive, never from a caller's dates or the worker's
    /// current cursor. Review will verify every helper and both receipts.
    pub async fn compare_registered_hours(
        &self,
        stored: &Stored<'_>,
        nodes: &SshNodes,
        archive: &metrilark_storage::ledger_archive::S3LedgerArchive,
    ) -> Result<serde_json::Value, FailoverError> {
        let pair = Pair::new(stored, nodes)?;
        let locked = Box::pin(Locked::read_locked(self, pair.id, false, true)).await?;
        Box::pin(self.compare_pair(locked, pair, archive)).await
    }

    /// Recheck a completed hourly pair after the initiating process exited.
    /// No new checkpoint or worker reservation may originate from this read.
    pub async fn recheck_registered_hours(
        &self,
        id: Uuid,
        nodes: &SshNodes,
        evidence: &(
             impl metrilark_storage::backup_store::ManifestHistory
             + metrilark_storage::backup_store::ManifestSink
         ),
        versions: &dyn metrilark_storage::backup_store::VersionedSource,
        archive: &metrilark_storage::ledger_archive::S3LedgerArchive,
    ) -> Result<serde_json::Value, FailoverError> {
        let mut locked = Box::pin(Locked::read_locked(self, id, false, true)).await?;
        let anchor = Box::pin(copy::restart(&mut locked)).await?;
        let expected = locked.live_ledger.ok_or(REFUSED)?;
        // Release the audit lock before reading either host or any objects.
        // Every subsequent commit revalidates the original completion pair.
        locked.tx.rollback().await?;
        let read = Box::pin(RemoteRead::open(
            nodes,
            id,
            Some(expected),
            evidence,
            versions,
            archive,
        ))
        .await
        .map_err(|_| CLOSED)?;
        let locked = Box::pin(Locked::read_locked(self, id, false, true)).await?;
        let pair = Pair {
            proof: Proof::Restart(&anchor, &read),
            endpoint: Endpoint::Remote(nodes, Slot::A),
            id,
        };
        Box::pin(self.compare_pair(locked, pair, archive)).await
    }

    async fn compare_pair(
        &self,
        mut locked: Locked,
        pair: Pair<'_>,
        archive: &metrilark_storage::ledger_archive::S3LedgerArchive,
    ) -> Result<serde_json::Value, FailoverError> {
        check(&locked, Some(pair))?;
        let rows = progress(&mut locked).await?;
        let [first, second] = rows.as_slice() else {
            return Err(CLOSED);
        };
        if first.id >= second.id || !matches!(locked.stages.last(), Some(Stage::Applied { .. })) {
            return Err(REFUSED);
        }
        let copy = pair.copy();
        copy::check(
            &mut locked,
            Some(copy.pin()),
            None,
            Some(first.id),
            Some(copy),
            Some(pair),
        )
        .await?
        .ok_or(REFUSED)?;
        let opened = locked.opened.ok_or(REFUSED)?;
        let count = archive::replay_length(&mut locked.tx, opened).await?;
        Box::pin(commit(locked, Some(pair))).await?;
        let plan = match pair.proof {
            Proof::Initial(_, chosen) => Box::pin(chosen.replay_suffix(archive, count)).await,
            Proof::Collect(..) => return Err(REFUSED),
            Proof::Restart(_, read) => Box::pin(read.replay_suffix(archive, count)).await,
        }
        .map_err(|_| CLOSED)?;
        Box::pin(self.compare_hours(pair.id, plan.as_ref(), pair.endpoint, Some(pair))).await
    }

    pub async fn resume_registered_hours(
        &self,
        stored: &Stored<'_>,
        nodes: &SshNodes,
        plan: Option<&ArchivePlan>,
    ) -> Result<LiveCheckpoint, FailoverError> {
        let pair = Pair::new(stored, nodes)?;
        Box::pin(self.hours_exchange(
            pair.id,
            plan,
            None,
            Some(pair.copy().pin()),
            pair.endpoint,
            Some(pair),
        ))
        .await
    }
}
