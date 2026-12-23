//! Independent first observation and read-only recheck for a first-generation restore.
//! Only the authenticated worker sees its ledger login. Only the actor
//! receives sealed rows and exclusions. Counts follow on the same socket,
//! from the very same read-only transaction, after journal confirmation.
use super::{
    Activation, ArtifactKind, Binding, Challenge, Closed, Cursor, DEADLINE, Inventory, Operation,
    PgPool, Producers, SeedStore, UnixStream, Uuid, active_request, frame, live_window, position,
    timeout, transport,
};
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_ingestion::budget_sampler::seed::sink_actor::{
    gap::ReceiptRef, verification::send_section,
};
use metrilark_metering::{ExclusionSpan, ReconcileExclusion, restore_capture::capture_inventory};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use tokio::io::AsyncWriteExt;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Span {
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) organization: Option<Uuid>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) project: Option<Uuid>,
    pub(crate) from: DateTime<Utc>,
    pub(crate) through: DateTime<Utc>,
    pub(crate) reason: Reason,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) enum Reason {
    Registry,
    Data,
    Ledger,
    Restore,
}

impl From<&ExclusionSpan> for Span {
    fn from(s: &ExclusionSpan) -> Self {
        Span {
            organization: s.organization_id,
            project: s.project_id,
            from: s.from,
            through: s.to,
            reason: match s.reason {
                ReconcileExclusion::DeletionRegistry => Reason::Registry,
                ReconcileExclusion::DataGap => Reason::Data,
                ReconcileExclusion::LedgerGap => Reason::Ledger,
                ReconcileExclusion::RestoreGapVersusClickhouse => Reason::Restore,
            },
        }
    }
}
impl From<&Span> for ExclusionSpan {
    fn from(s: &Span) -> Self {
        ExclusionSpan {
            organization_id: s.organization,
            project_id: s.project,
            from: s.from,
            to: s.through,
            reason: match s.reason {
                Reason::Registry => ReconcileExclusion::DeletionRegistry,
                Reason::Data => ReconcileExclusion::DataGap,
                Reason::Ledger => ReconcileExclusion::LedgerGap,
                Reason::Restore => ReconcileExclusion::RestoreGapVersusClickhouse,
            },
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Order {
    pub reservation: Uuid,
    pub archive: BTreeMap<NaiveDate, [u8; 32]>,
    pub organizations: BTreeSet<Uuid>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Range {
    reservation: Uuid,
    cut: Cursor,
    from: NaiveDate,
    through: NaiveDate,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Supplement {
    range: Range,
    snapshot: [u8; 32],
    sealed: Vec<serde_json::Value>,
    exclusions: Vec<Span>,
}

impl Range {
    pub(super) fn check(&self, binding: &Binding) -> Result<(), Closed> {
        if self.reservation.is_nil()
            || self.from > self.through
            || self.through.succ_opt().is_none()
            || self.cut.position.is_none()
            || binding.target.epoch != 1
            || transport::challenge(&active_request(binding), position(self.cut))?
                != (binding.clone(), self.cut)
        {
            return Err(Closed::Scope);
        }
        Ok(())
    }

    pub(super) async fn answer(
        self,
        mut socket: UnixStream,
        pool: &PgPool,
        binding: &Binding,
    ) -> Result<(), Closed> {
        self.check(binding)?;
        timeout(DEADLINE, frame::end(&mut socket))
            .await
            .map_err(|_| Closed::Session)??;
        let request = active_request(binding);
        let rows = capture_inventory(pool, &request, self.from, self.through)
            .await
            .map_err(|_| Closed::CpUnavailable)?
            .into_rows();
        if (rows.from, rows.through) != (self.from, self.through)
            || rows.capture.request != request
            || rows.capture.cut != self.cut.position.map(|p| (p.txid, p.seq))
        {
            return Err(Closed::SourceChanged);
        }
        let header = Supplement {
            range: self,
            snapshot: rows.capture.digest,
            sealed: rows.sealed,
            exclusions: rows.exclusions.iter().map(Span::from).collect(),
        };
        let parts = transport::worker_parts(rows.capture)?;
        frame::write(&mut socket, &header).await?;
        send_section(socket, parts).await
    }

    async fn receive(self, worker: &mut UnixStream) -> Result<Supplement, Closed> {
        timeout(DEADLINE, async {
            Challenge::Inventory {
                request: self.clone(),
            }
            .send(worker)
            .await?;
            worker.shutdown().await.map_err(|_| Closed::Session)?;
            let header: Supplement = frame::read(worker).await?;
            if self != header.range || header.snapshot == [0; 32] {
                return Err(Closed::Conflict);
            }
            Ok(header)
        })
        .await
        .map_err(|_| Closed::Session)?
    }
}

impl Order {
    fn range(&self, op: &Operation) -> Result<Range, Closed> {
        let range = Range {
            reservation: self.reservation,
            cut: op.source.frozen_cut,
            from: *self.archive.keys().next().ok_or(Closed::Coverage)?,
            through: *self.archive.keys().next_back().ok_or(Closed::Coverage)?,
        };
        if self.archive.len() as i64 != (range.through - range.from).num_days() + 1
            || self.archive.values().any(|d| *d == [0; 32])
            || self.organizations.is_empty()
            || self.organizations.iter().any(Uuid::is_nil)
        {
            return Err(Closed::Coverage);
        }
        range.check(&op.binding(ArtifactKind::SeedVerification))?;
        Ok(range)
    }

    pub(crate) fn check(&self, op: &Operation) -> Result<(), Closed> {
        self.range(op).map(drop)
    }

    pub(crate) async fn start(
        &self,
        store: &SeedStore,
        op: &Operation,
        exposure: ReceiptRef,
        status: Uuid,
        activation: Activation,
        prior: Option<&super::Receipt>,
    ) -> Result<(Inventory, Producers), Closed> {
        let range = self.range(op)?;
        let check = live_window::baseline_check(store, op, status)?;
        let window = check.expected();
        let binding = op.binding(ArtifactKind::SeedVerification);
        let request = active_request(&binding);
        let through = position(range.cut);
        let held =
            transport::read_live_hours(store, op, exposure, status, &request, through, &window)?;
        if held.seed_generations != 0
            || !held.increments.is_empty()
            || store
                .verification_body(&binding, range.cut)?
                .as_ref()
                .map(|body| body.receipt())
                != prior
        {
            return Err(Closed::Conflict);
        }
        let segment = held.body.ok_or(Closed::Partial)?;
        let gate = live_window::hours::Request::first(check, segment.sha256);
        gate.validate(&binding)?;
        let mut peers = activation.pair(&binding).await?;
        gate.release(&mut peers.journal.1).await?;
        let header = range.receive(&mut peers.worker.1).await?;
        let mut inventory = Inventory {
            request,
            window,
            scope_pin: [0; 32],
            required_cut: through,
            archive_from: header.range.from,
            archive_through: header.range.through,
            archive_digests: self.archive.clone(),
            organizations: self.organizations.clone(),
            sealed_usage: header.sealed,
            exclusions: header.exclusions.iter().map(ExclusionSpan::from).collect(),
        };
        inventory.bind_first(&segment, header.snapshot)?;
        if inventory.challenge(through)? != (binding, header.range.cut) {
            return Err(Closed::Conflict);
        }
        Ok((inventory, peers))
    }
}

#[cfg(test)]
#[path = "inventory_tests.rs"]
mod tests;
