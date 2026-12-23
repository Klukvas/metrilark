//! First-generation preflight. Compare independently captured evidence
//! before reserving a pair, then require the registered actor to attest
//! both projections. This does not release a pause or complete step 15.
use super::{
    AnalyticsHttp, HeldSource, LedgerSnapshot, Outcome, Receipt, S3LedgerArchive,
    WindowConsistency, WorkerSection, archive, archive_manifest, hourly, run_ledger, scope_digest,
    transport::{Inventory, LiveCheckpoint},
    unavailable,
};
use crate::backup::ledger::{LedgerCopy, LedgerPin};
use crate::{
    host::recovery::Endpoint,
    restore::{
        cp_failover::Failover,
        cp_restore::ledger::{archive_load::ArchivePlan, sha256},
    },
};
use metrilark_metering::restore_capture::ControlInventory;
use serde_json::Value;

#[derive(Debug)]
pub struct LiveObservation(LedgerSnapshot, LedgerPin);

impl LiveObservation {
    /// The caller obtains the held segment and fresh window confirmation
    /// independently of the worker. No worker credentials enter the operator.
    pub async fn prepare(
        cp: &Failover,
        store: &S3LedgerArchive,
        copy: &LedgerCopy,
        control: ControlInventory,
        source: HeldSource,
        window: WindowConsistency,
    ) -> Result<Self, Outcome> {
        let missing = || unavailable("ledger_hourly_evidence_unavailable");
        let WindowConsistency::NotApplicable(status) = &window else {
            return Err(missing());
        };
        let segment = source.body.as_ref().ok_or_else(missing)?;
        let control = control.into_rows();
        let worker = WorkerSection::from_capture(control.capture).ok_or_else(missing)?;
        let request = worker.receipt.request.clone();
        if (control.from, control.through) != (copy.pin().from, copy.pin().through)
            || !copy.matches_origin(request.dataset_id, request.activation_id, request.epoch)
            || request.epoch != 1
            || source.seed_generations != 0
            || !source.increments.is_empty()
            || segment.from_cut.is_some()
            || segment.to_cut.is_none()
            || segment.to_cut != worker.receipt.cut
            || status.status_receipt_id.is_nil()
        {
            return Err(missing());
        }
        let organizations = cp
            .restore_organizations()
            .await
            .map_err(|_| unavailable("ledger_organization_inventory"))?;
        let digests = archive_manifest::pinned(store, copy).await?;
        let mut snapshot = LedgerSnapshot {
            scope_pin: [0; 32],
            required_cut: segment.to_cut,
            source_receipt: Receipt {
                request: request.clone(),
                cut: segment.to_cut,
                digest: sha256(&segment.sha256),
            },
            request,
            source,
            cp: worker.actuals,
            cp_receipt: worker.receipt,
            active: status.active.clone(),
            window,
            archive_from: control.from,
            archive_through: control.through,
            archive_digests: digests,
            sealed_usage: control.sealed,
            organizations,
            production_environments: worker.production,
            exclusions: control.exclusions,
        };
        snapshot.scope_pin = scope_digest(&snapshot);
        hourly::control(&snapshot)?;
        let days = archive::read(store, &snapshot).await?;
        archive::compare(&snapshot, &days)?;
        Ok(Self(snapshot, copy.pin().clone()))
    }

    /// Only for a verified replay of both sections and the independently
    /// pinned manifest. The comparison service never opens a billing pool.
    pub(crate) async fn replay(
        snapshot: &LedgerSnapshot,
        copy: &LedgerCopy,
        store: &S3LedgerArchive,
        analytics: &AnalyticsHttp,
    ) -> Outcome {
        let r = &snapshot.request;
        if r.epoch != 1
            || !copy.matches_origin(r.dataset_id, r.activation_id, r.epoch)
            || (snapshot.archive_from, snapshot.archive_through)
                != (copy.pin().from, copy.pin().through)
        {
            return unavailable("ledger_archive_binding");
        }
        match archive_manifest::pinned(store, copy).await {
            Ok(days) if days == snapshot.archive_digests => {}
            Ok(_) => return unavailable("ledger_archive_binding"),
            Err(outcome) => return outcome,
        }
        run_ledger(store, analytics, snapshot).await
    }

    pub fn archive_pin(&self) -> &LedgerPin {
        &self.1
    }

    pub fn inventory(&self) -> Inventory {
        let s = &self.0;
        Inventory {
            request: s.request.clone(),
            required_cut: s.required_cut,
            scope_pin: s.scope_pin,
            window: s.window.clone(),
            archive_from: s.archive_from,
            archive_through: s.archive_through,
            archive_digests: s.archive_digests.clone(),
            sealed_usage: s.sealed_usage.clone(),
            organizations: s.organizations.clone(),
            exclusions: s.exclusions.clone(),
        }
    }

    /// Diagnostic comparison only. Re-read all objects and include
    /// organizations that have no CP activity at this cut.
    pub async fn compare(
        &self,
        cp: &Failover,
        store: &S3LedgerArchive,
        analytics: &AnalyticsHttp,
    ) -> Result<Value, Outcome> {
        let check = async || match cp.restore_organizations().await {
            Ok(current) if current == self.0.organizations => Ok(()),
            _ => Err(unavailable("ledger_organization_inventory")),
        };
        check().await?;
        let result = run_ledger(store, analytics, &self.0).await;
        check().await?;
        match result {
            Outcome::Passed(details) => Ok(details),
            other => Err(other),
        }
    }

    /// The check is valid only for the operation retained by the actor.
    /// The second exchange checks files and status again without launching
    /// the billing producer or holding a DB lock during analytics reads.
    pub async fn confirm_on(
        &self,
        cp: &Failover,
        plan: Option<&ArchivePlan>,
        endpoint: Endpoint<'_>,
        store: &S3LedgerArchive,
        analytics: &AnalyticsHttp,
    ) -> Result<(LiveCheckpoint, Value), Outcome> {
        let inventory = self.inventory();
        let confirm = async || {
            Box::pin(cp.check_planned_hours_on(
                self.0.request.operation_id,
                plan,
                &inventory,
                self.archive_pin(),
                endpoint,
            ))
            .await
            .map_err(|_| unavailable("ledger_hourly_evidence_unavailable"))
        };
        let original = Box::pin(confirm()).await?;
        let details = Box::pin(self.compare(cp, store, analytics)).await?;
        if Box::pin(confirm()).await? != original {
            return Err(unavailable("ledger_hourly_evidence_unavailable"));
        }
        Ok((original, details))
    }
}
