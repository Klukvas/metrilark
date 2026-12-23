//! Control-plane side of the host exchange. The actor returns pins and
//! the final corrections. It never receives a pool or an audit login.
use super::{
    ArchivePlan, ArtifactKind, CLOSED, Closed, CpArchiveLoader, Failover, FailoverError, Frozen,
    Future, GapRun, Locked, Operation, REFUSED, Receipt, ReceiptRef, Stage, Uuid, archive,
};
use crate::host::recovery::{self, Measured};
use crate::restore::journal::{exposure::ExposureSnapshot, live::Witness};
use metrilark_ingestion::journal_readback::{derived_uuid, hex};
use sha2::{Digest, Sha256};

/// Short-lived authority to start the first capture. A fresh request in
/// the same pause with identical inputs yields the same actor commitment.
#[derive(Debug)]
pub struct GapOpening {
    op: Operation,
    journal: ExposureSnapshot,
    pause: Uuid,
    planned: Option<ReceiptRef>,
    exposure_id: Uuid,
    volume: Option<Uuid>,
}

/// Selecting a retry never triggers a new read of the original journal.
#[derive(Debug)]
pub enum GapStart {
    Capture(Box<GapOpening>),
    Resume(Box<GapRun>),
}

impl GapOpening {
    pub fn operation(&self) -> &Operation {
        &self.op
    }
    pub fn pause(&self) -> Uuid {
        self.pause
    }

    pub fn exposure_id(&self) -> Uuid {
        self.exposure_id
    }

    pub async fn freeze_on(&self, slot: recovery::Endpoint<'_>) -> Result<Frozen, FailoverError> {
        recovery::before_archive(
            slot,
            &self.op,
            self.journal.clone(),
            self.exposure_id,
            self.volume,
        )
        .await
        .map_err(|_| CLOSED)
    }
}

pub(super) fn exposure_id(
    pause: Uuid,
    op: &Operation,
    journal: &ExposureSnapshot,
    planned: Option<ReceiptRef>,
    witness: Option<&Witness>,
) -> Result<Uuid, FailoverError> {
    journal.check_operation(op).map_err(|_| REFUSED)?;
    let mut hash = Sha256::new().chain_update(b"metrilark-gap-opening-v1\0");
    serde_json::to_writer(&mut hash, &(pause, op, journal, planned)).map_err(|_| REFUSED)?;
    if let Some(w) = witness {
        hash.update(b"\0metrilark-live-witness-v1\0");
        serde_json::to_writer(&mut hash, w).map_err(|_| REFUSED)?;
    }
    let digest: [u8; 32] = hash.finalize().into();
    Ok::<Uuid, FailoverError>(derived_uuid("metrilark-gap-exposure-v1", &[&hex(&digest)]))
}

impl Failover {
    /// The operation and archive are the original, trusted step inputs.
    /// A snapshot is mandatory on first capture and optional on restart.
    /// A failed replay must never become a request for fresh evidence.
    pub async fn recover_gap_on(
        &self,
        endpoint: recovery::Endpoint<'_>,
        op: &Operation,
        journal: Option<&ExposureSnapshot>,
        plan: Option<&ArchivePlan>,
        loader: &mut CpArchiveLoader,
        writer: &mut super::CpGapWriter,
    ) -> Result<Vec<Uuid>, FailoverError> {
        let run = match self.select_gap(op, journal, plan).await? {
            GapStart::Capture(opening) => {
                let frozen = opening.freeze_on(endpoint).await?;
                self.pin_frozen(&opening, &frozen, plan).await?
            }
            GapStart::Resume(run) => *run,
        };
        run.finish_on(endpoint, plan, loader, writer).await
    }

    /// Do not hold an audit transaction across the initial two-producer
    /// capture. Recheck both the pause and helper history when pinning.
    pub async fn begin_gap(
        &self,
        op: &Operation,
        journal: &ExposureSnapshot,
        plan: Option<&ArchivePlan>,
    ) -> Result<GapOpening, FailoverError> {
        match self.select_gap(op, Some(journal), plan).await? {
            GapStart::Capture(opening) => Ok(*opening),
            GapStart::Resume(_) => Err(REFUSED),
        }
    }

    pub async fn select_gap(
        &self,
        op: &Operation,
        journal: Option<&ExposureSnapshot>,
        plan: Option<&ArchivePlan>,
    ) -> Result<GapStart, FailoverError> {
        self.select_bound(op, journal, plan, None).await
    }

    pub(super) async fn select_bound(
        &self,
        op: &Operation,
        journal: Option<&ExposureSnapshot>,
        plan: Option<&ArchivePlan>,
        witness: Option<&Witness>,
    ) -> Result<GapStart, FailoverError> {
        let unchanged = op.unchanged_journal().map_err(|_| REFUSED)?;
        if op.scope.from_hour >= op.scope.to_hour
            || unchanged != witness.is_some()
            || (unchanged && journal.is_none())
        {
            return Err(REFUSED);
        }
        let volume = witness.map(|w| w.volume);
        let planned = archive::planned(plan)?;
        let mut state = Locked::acquire(self, op.operation_id, false).await?;
        let pause = state.pause;
        let exposure_id = journal
            .map(|journal| exposure_id(pause, op, journal, planned, witness))
            .transpose()?;
        if let Some(&Stage::Before {
            source,
            window,
            inventory,
            ref live,
            ..
        }) = state.stages.first()
        {
            super::live::match_binding(op, live.as_deref())?;
            if volume != state.live_volume
                || exposure_id.is_some_and(|id| id != source.id)
                || archive::replay_inventory(source, plan)? != inventory
            {
                return Err(REFUSED);
            }
            state.tx.commit().await?;
            return Ok(GapStart::Resume(Box::new(GapRun {
                cp: self.clone(),
                op: op.clone(),
                volume,
                pause,
                source,
                window,
                inventory,
            })));
        }
        let journal = journal.ok_or(REFUSED)?;
        let exposure_id = exposure_id.ok_or(REFUSED)?;
        if unchanged {
            state.check_cursor(op).await?;
        }
        archive::history(&mut state.tx, pause, None).await?;
        state.tx.commit().await?;
        Ok(GapStart::Capture(Box::new(GapOpening {
            op: op.clone(),
            journal: journal.clone(),
            pause,
            planned,
            exposure_id,
            volume,
        })))
    }

    pub async fn pin_frozen(
        &self,
        opening: &GapOpening,
        frozen: &Frozen,
        plan: Option<&ArchivePlan>,
    ) -> Result<GapRun, FailoverError> {
        if opening.volume.is_some() {
            return Err(REFUSED);
        }
        let (state, run) = self.stage_bound(opening, frozen, plan, None).await?;
        state.tx.commit().await?;
        Ok(run)
    }

    pub(super) async fn stage_bound(
        &self,
        opening: &GapOpening,
        frozen: &Frozen,
        plan: Option<&ArchivePlan>,
        origin: Option<[u8; 32]>,
    ) -> Result<(Locked, GapRun), FailoverError> {
        if frozen.operation() != &opening.op
            || frozen.source().id != opening.exposure_id
            || !frozen.confirms(&opening.journal)
            || archive::planned(plan)? != opening.planned
        {
            return Err(REFUSED);
        }
        let mut state = Locked::acquire(self, opening.op.operation_id, false).await?;
        if state.pause != opening.pause {
            return Err(REFUSED);
        }
        if state.stages.is_empty() {
            archive::history(&mut state.tx, state.pause, None).await?;
        }
        self.stage_source(state, frozen, plan, opening.volume, origin)
            .await
    }

    pub async fn resume_gap_on(
        &self,
        op: &Operation,
        slot: recovery::Endpoint<'_>,
    ) -> Result<GapRun, FailoverError> {
        self.resume_gap_with(op, |source| recovery::reopen(slot, op, source, None))
            .await
    }
}

impl GapRun {
    pub(super) async fn finish_on(
        &self,
        endpoint: recovery::Endpoint<'_>,
        plan: Option<&ArchivePlan>,
        loader: &mut CpArchiveLoader,
        writer: &mut super::CpGapWriter,
    ) -> Result<Vec<Uuid>, FailoverError> {
        self.load_on(endpoint, plan, loader).await?;
        self.capture_on(endpoint).await?;
        self.apply_on(endpoint, writer).await
    }

    pub async fn apply_on(
        &self,
        slot: recovery::Endpoint<'_>,
        writer: &mut super::CpGapWriter,
    ) -> Result<Vec<Uuid>, FailoverError> {
        self.apply_from(writer, None, |source, archive, receipt, pin| {
            recovery::prepare(slot, &self.op, source, archive, receipt, pin, self.volume)
        })
        .await
    }

    pub async fn load_on(
        &self,
        slot: recovery::Endpoint<'_>,
        plan: Option<&ArchivePlan>,
        loader: &mut CpArchiveLoader,
    ) -> Result<(), FailoverError> {
        self.load_with(plan, loader, |source| {
            recovery::reopen(slot, &self.op, source, self.volume)
        })
        .await
    }

    pub async fn capture_on(&self, slot: recovery::Endpoint<'_>) -> Result<(), FailoverError> {
        self.capture_with(|source, archive, expected| {
            recovery::gap_actuals(slot, &self.op, source, archive, expected, self.volume)
        })
        .await
    }

    /// Keep the pause and helper barrier locked from selection through
    /// verification. After a successful pin the host may only read it back.
    pub async fn capture_with<F>(
        &self,
        read: impl FnOnce(ReceiptRef, Option<ReceiptRef>, Option<Receipt>) -> F,
    ) -> Result<(), FailoverError>
    where
        F: Future<Output = Result<Measured, Closed>>,
    {
        self.capture_checked(None, read).await
    }

    pub(super) async fn capture_checked<F>(
        &self,
        scope: Option<super::guard::Source<'_>>,
        read: impl FnOnce(ReceiptRef, Option<ReceiptRef>, Option<Receipt>) -> F,
    ) -> Result<(), FailoverError>
    where
        F: Future<Output = Result<Measured, Closed>>,
    {
        let state = self.lock(false).await?;
        let measured = Box::pin(self.measure(&state, read)).await?;
        Box::pin(super::guard::protected(scope, async |_| {
            Box::pin(self.record_capture(state, measured)).await
        }))
        .await
    }

    pub(super) async fn measure<F>(
        &self,
        state: &Locked,
        read: impl FnOnce(ReceiptRef, Option<ReceiptRef>, Option<Receipt>) -> F,
    ) -> Result<(Receipt, super::CorrectionPin), FailoverError>
    where
        F: Future<Output = Result<Measured, Closed>>,
    {
        let archive = self.archive(state)?;
        let expected = match state.stages.get(2) {
            Some(Stage::Captured { receipt, .. }) => Some(receipt.as_ref()),
            None => None,
            _ => return Err(REFUSED),
        };
        read(self.source, archive, expected.cloned())
            .await
            .map_err(|_| CLOSED)?
            .into_receipt(&self.op, self.source, archive)
            .map_err(|_| REFUSED)
    }

    pub(super) async fn record_capture(
        &self,
        mut state: Locked,
        (receipt, corrections): (Receipt, super::CorrectionPin),
    ) -> Result<(Locked, ()), FailoverError> {
        state.check_live_pin().await?;
        if receipt.envelope.binding != self.op.binding(ArtifactKind::SeedGapActuals)
            || receipt.envelope.cursor != self.op.source.cp_cursor
        {
            return Err(REFUSED);
        }
        if let Some(Stage::Captured {
            receipt: pin,
            corrections: committed,
        }) = state.stages.get(2)
        {
            if **pin != receipt || *committed != corrections {
                return Err(REFUSED);
            }
            return Ok((state, ()));
        }
        state
            .append(Stage::Captured {
                receipt: Box::new(receipt),
                corrections,
            })
            .await?;
        Ok((state, ()))
    }
}
