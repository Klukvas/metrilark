//! Advisory read immediately after billing reconciliation, before opening
//! ingestion. This does not start a worker, write a receipt or remove a pause.
use super::super::transition;
use super::{Failover, FailoverError, Operation, Run, Uuid, origin::Observation};
use crate::restore::journal::{live, rollback::CursorLead};
use crate::{fencing::node::SshNodes, host::cut_store::selection::wire::RemoteRead};
use crate::{host::recovery::Endpoint, restore::core::host_record::Slot};
use chrono::{DateTime, Utc};
use metrilark_storage::{
    backup_store::{ManifestHistory, ManifestSink, VersionedSource},
    ledger_archive::S3LedgerArchive,
};
use sqlx::PgPool;

const CLOSED: FailoverError = FailoverError("restore_journal_worker_unconfirmed");

#[derive(PartialEq, Eq)]
pub(in crate::restore::cp_failover) struct WorkerAnchor {
    pub(super) pause: Uuid,
    pub(super) operation: Operation,
    pub(super) observed: Observation,
    pub(super) organizations: [u8; 32],
    pub(super) hours: Box<super::hours::RegisteredHours>,
    pub(super) copy: super::hours::WorkerSelection,
}

impl std::fmt::Debug for WorkerAnchor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerAnchor").finish_non_exhaustive()
    }
}

impl WorkerAnchor {
    pub(in crate::restore::cp_failover) async fn check_members(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), FailoverError> {
        let members = super::hours::organizations(tx).await?;
        if Failover::organization_digest(&members) != self.organizations {
            return Err(FailoverError("ledger_organization_inventory"));
        }
        Ok(())
    }

    pub(in crate::restore::cp_failover) fn replay_window(
        &self,
    ) -> crate::restore::verify::ledger::replay_window::ReplayWindow {
        let pin = self.ledger_pin();
        crate::restore::verify::ledger::replay_window::ReplayWindow {
            cut: self.operation.source.frozen_cut,
            target: self.operation.target,
            scope: self.operation.scope.clone(),
            organizations: self.organizations,
            archive_from: pin.from,
            archive_through: pin.through,
        }
    }

    pub(in crate::restore::cp_failover) fn ledger_pin(&self) -> &crate::backup::ledger::LedgerPin {
        self.copy.ledger_pin()
    }
}

/// Installed peers and read sources. The operation's audit trail selects
/// the archive and cut. No caller-supplied receipt or local file is used.
pub struct RegisteredArchive<'a, T> {
    pub nodes: &'a SshNodes,
    pub evidence: &'a T,
    pub versions: &'a dyn VersionedSource,
    pub archive: &'a S3LedgerArchive,
}

impl<T> std::fmt::Debug for RegisteredArchive<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredArchive").finish_non_exhaustive()
    }
}

struct Inspection {
    original: Box<WorkerAnchor>,
    digest: [u8; 32],
    since: DateTime<Utc>,
}

impl Failover {
    /// Reopen both retained sections on the registered node and fetch the
    /// current CP, journal, archive and analytics again. This diagnostic
    /// alone does not authorize resuming reports.
    pub async fn compare_verify_archive(
        &self,
        attempt: &super::super::verify::Attempt,
        sources: &RegisteredArchive<'_, impl ManifestHistory + ManifestSink>,
    ) -> Result<serde_json::Value, FailoverError> {
        use crate::host::recovery::HoursJob;
        Box::pin(self.check_verify_archive(attempt, sources)).await?;
        let anchor = attempt.registered_anchor().ok_or(CLOSED)?;
        let saved = &anchor.hours;
        let source = super::HoursSource {
            volume: anchor.observed.volume,
            operation: anchor.operation.clone(),
            exposure: saved.exposure,
            status: saved.status,
            scope: saved.scope,
        };
        let job = HoursJob::reopen(&source, saved.manifest, &saved.prior).map_err(|_| CLOSED)?;
        let endpoint = Endpoint::Remote(sources.nodes, Slot::A);
        let summary = Box::pin(job.compare(
            endpoint,
            &source,
            anchor.ledger_pin().clone(),
            Some(attempt.comparison_id()),
        ))
        .await
        .map_err(|_| CLOSED)?;
        // Both fresh reads have completed. Recheck the attempt and both
        // registrations after the final actor has released its slot.
        Box::pin(self.check_verify_archive(attempt, sources)).await?;
        super::hours::comparison_summary(summary)
    }

    /// Diagnostic for the pending step 15 only. Neither historical hour
    /// counts nor agreement of the two peers can certify live billing.
    pub async fn check_verify_archive(
        &self,
        attempt: &super::super::verify::Attempt,
        sources: &RegisteredArchive<'_, impl ManifestHistory + ManifestSink>,
    ) -> Result<(), FailoverError> {
        let anchor = attempt.registered_anchor().ok_or(CLOSED)?;
        let op = &anchor.operation;
        let id = op.operation_id;
        let key = anchor.observed.ledger.ok_or(CLOSED)?;
        let cut = anchor.observed.registered_cut.ok_or(CLOSED)?;
        if !op.unchanged_journal().map_err(|_| CLOSED)?
            || op.target.epoch != 1
            || op.target != op.source.cp_cursor.origin
        {
            return Err(CLOSED);
        }
        let current = async || {
            let mut tx = self.pool.begin().await?;
            Box::pin(attempt.recheck(&mut tx, self.run)).await?;
            anchor.check_members(&mut tx).await?;
            Ok::<_, FailoverError>(tx)
        };
        Box::pin(current()).await?.rollback().await?;
        let read = Box::pin(RemoteRead::open(
            sources.nodes,
            id,
            Some(key),
            sources.evidence,
            sources.versions,
            sources.archive,
        ))
        .await
        .map_err(|_| CLOSED)?;
        anchor.copy.check(read.copy(), op)?;
        let locks = Box::pin(read.lock_comparison(id, anchor.copy.pin, cut))
            .await
            .map_err(|_| CLOSED)?;
        Box::pin(super::guard::held_transaction(locks, None, async |_| {
            let tx = Box::pin(current()).await?;
            Ok((tx, ()))
        }))
        .await?;
        if read.binding(id).map_err(|_| CLOSED)? != key {
            return Err(CLOSED);
        }
        Box::pin(current()).await?.rollback().await?;
        Ok(())
    }

    /// Compare both registered peers and the live journal. This diagnostic
    /// leaves billing, ingestion, reports and the audit log untouched.
    pub async fn check_registered_journal(
        &self,
        id: Uuid,
        since: DateTime<Utc>,
        journal: &PgPool,
        sources: &RegisteredArchive<'_, impl ManifestHistory + ManifestSink>,
    ) -> Result<(), FailoverError> {
        let inspection = Box::pin(self.inspect_worker(id, since, journal)).await?;
        let original = &inspection.original;
        let key = original.observed.ledger.ok_or(CLOSED)?;
        original.observed.quiet.ok_or(CLOSED)?;
        // Object I/O must finish before taking the leader or either host lock.
        let read = Box::pin(RemoteRead::open(
            sources.nodes,
            id,
            Some(key),
            sources.evidence,
            sources.versions,
            sources.archive,
        ))
        .await
        .map_err(|_| CLOSED)?;
        original.copy.check(read.copy(), &original.operation)?;
        Box::pin(inspection.recheck(self)).await?.rollback().await?;
        Box::pin(inspection.run(self, journal, Some((&read, sources.nodes)))).await
    }

    /// This diagnostic only checks an unchanged registered first generation.
    /// No receipt, volume, cursor or requested end position comes from the
    /// caller. A successful return is not an admission token.
    pub async fn check_unchanged_journal(
        &self,
        id: Uuid,
        since: DateTime<Utc>,
        journal: &PgPool,
    ) -> Result<(), FailoverError> {
        let inspection = Box::pin(self.inspect_worker(id, since, journal)).await?;
        Box::pin(inspection.run(self, journal, None)).await
    }

    async fn inspect_worker(
        &self,
        id: Uuid,
        since: DateTime<Utc>,
        journal: &PgPool,
    ) -> Result<Inspection, FailoverError> {
        if self.run != Run::Restore || id.is_nil() || journal.options().get_max_connections() < 2 {
            return Err(CLOSED);
        }
        let mut tx = self.pool.begin().await?;
        let (original, digest) = Box::pin(transition::before_ingestion(&mut tx, since)).await?;
        tx.rollback().await?;
        let op = &original.operation;
        if op.operation_id != id
            || !op.unchanged_journal().map_err(|_| CLOSED)?
            || op.target.epoch != 1
            || op.target != op.source.cp_cursor.origin
            || original.observed.registered_cut.is_none()
        {
            return Err(CLOSED);
        }

        Ok(Inspection {
            original,
            digest,
            since,
        })
    }
}

impl Inspection {
    async fn recheck(
        &self,
        cp: &Failover,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, FailoverError> {
        let mut tx = cp.pool.begin().await?;
        let (current, digest) = Box::pin(transition::before_ingestion(&mut tx, self.since)).await?;
        if current != self.original || digest != self.digest {
            return Err(CLOSED);
        }
        Ok(tx)
    }

    async fn run(
        &self,
        cp: &Failover,
        journal: &PgPool,
        read: Option<(&RemoteRead<'_>, &SshNodes)>,
    ) -> Result<(), FailoverError> {
        let mut lead = CursorLead::take(journal).await.map_err(|_| CLOSED)?;
        let result = Box::pin(self.check_worker(cp, journal, &mut lead, read)).await;
        lead.release().await;
        result
    }

    async fn check_worker(
        &self,
        cp: &Failover,
        journal: &PgPool,
        lead: &mut CursorLead,
        read: Option<(&RemoteRead<'_>, &SshNodes)>,
    ) -> Result<(), FailoverError> {
        let original = &self.original;
        let cursor = original.observed.cursor;
        let at = original.observed.mirror_at.ok_or(CLOSED)?;
        let mut held = live::after_worker(journal, original.operation.source.frozen_cut, at)
            .await
            .map_err(|_| CLOSED)?;
        held.require_worker_cut().await.map_err(|_| CLOSED)?;
        let flush = held.flush_lsn;
        Box::pin(held.monitor(lead, async |witness, snapshot, check| {
            snapshot
                .check_operation(&original.operation)
                .map_err(|_| CLOSED)?;
            let source = witness.original(cursor, at).map_err(|_| CLOSED)?;
            original.observed.check_journal(&source, snapshot)?;
            if let Some((read, nodes)) = read {
                let id = original.operation.operation_id;
                let cut = original.observed.registered_cut.ok_or(CLOSED)?;
                // A quiet probe takes the local slot and store locks. Run
                // it only outside the two guarded sessions, with the
                // journal leader and original cursor still held.
                let pin = original.observed.quiet.ok_or(CLOSED)?;
                let quiet = async || {
                    check.confirm().await.map_err(|_| CLOSED)?;
                    Box::pin(pin.recheck(
                        Endpoint::Remote(nodes, Slot::A),
                        id,
                        original.pause,
                        cursor,
                        &source,
                        flush,
                    ))
                    .await
                    .map_err(|_| CLOSED)?;
                    check.confirm().await.map_err(|_| CLOSED)
                };
                quiet().await?;
                let locks = Box::pin(read.lock_comparison(id, original.copy.pin, cut))
                    .await
                    .map_err(|_| CLOSED)?;
                Box::pin(super::guard::held_transaction(
                    locks,
                    Some(&check),
                    async |_| {
                        live::compare_worker(journal, at, witness, snapshot)
                            .await
                            .map_err(|_| CLOSED)?;
                        let tx = Box::pin(self.recheck(cp)).await?;
                        Ok((tx, ()))
                    },
                ))
                .await?;
                quiet().await?;
                // Recheck expiry even when the last response was delayed.
                if Some(read.binding(id).map_err(|_| CLOSED)?) != original.observed.ledger {
                    return Err(CLOSED);
                }
            }
            // Include changes during the final peer reply in both checks.
            live::compare_worker(journal, at, witness, snapshot)
                .await
                .map_err(|_| CLOSED)?;
            let tx = Box::pin(self.recheck(cp)).await?;
            check.confirm().await.map_err(|_| CLOSED)?;
            tx.commit().await?;
            Ok::<_, FailoverError>(())
        }))
        .await
        .map_err(|_| CLOSED)??;
        // An early return drops `held`: its sqlx transaction rolls back and the FOR SHARE locks end.
        held.release().await.map_err(|_| CLOSED)
    }
}
