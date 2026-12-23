//! The seed steps of a restore (2-03 handoff; ADR-0001 §4а; metering «Эпохи
//! журнала»): `hold_old_source` before the target generation is reserved,
//! then — once the target is active and the CP ledger receipt is final —
//! `final_staged` and `apply_verified`. A restore that closes before the
//! reserve releases its hold, so the old source counts again.
//!
//! The seed operation *is* the journal operation: its id is
//! `journal_meta.operation_id` of the target, never a fresh one. The stage
//! refuses before any seed call when the two differ.

use std::future::Future;

use metrilark_ingestion::budget_sampler::seed::{
    ArtifactKind, Closed, FinalLedgerReceipt, HeldSource, Marker, Operation, Origin, Outcome,
    Scope, SeedControlPlane, SeedProducer, SeedSink, SourceContext, StagedInput,
};
use metrilark_metering::WindowConsistency;
use uuid::Uuid;

mod window;
pub use window::WindowPins;

/// The producer calls a restore makes; the real one is `SeedProducer`.
/// `Send` futures, so a restore built on them can run on a spawned task.
pub trait SeedSteps {
    fn hold_old_source(
        &mut self,
        operation: &Operation,
    ) -> impl Future<Output = Result<HeldSource, Closed>> + Send;
    fn release_held(
        &mut self,
        operation: &Operation,
        held: &HeldSource,
    ) -> impl Future<Output = Result<(), Closed>> + Send;
    fn final_staged(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
    ) -> impl Future<Output = Result<StagedInput, Closed>> + Send;
    fn apply_verified(&mut self, operation: &Operation) -> impl Future<Output = Outcome> + Send;
    /// Read the committed SQL marker through the sampler's connection.
    fn read_verified(
        &mut self,
        operation: &Operation,
    ) -> impl Future<Output = Result<Marker, Closed>> + Send;
    /// Full comparison before the first admission.
    fn read_window(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
    ) -> impl Future<Output = Result<WindowConsistency, Closed>> + Send;
    /// Read-only, including on an already active journal. A stored proof
    /// must never cause another stage, apply or leadership acquisition.
    fn replay_window(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
        pin: Uuid,
    ) -> impl Future<Output = Result<(StagedInput, WindowConsistency), Closed>> + Send;
}

impl<S, C> SeedSteps for SeedProducer<S, C>
where
    S: SeedSink + Send,
    C: SeedControlPlane + Send,
{
    async fn hold_old_source(&mut self, operation: &Operation) -> Result<HeldSource, Closed> {
        SeedProducer::hold_old_source(self, operation).await
    }
    async fn release_held(
        &mut self,
        operation: &Operation,
        held: &HeldSource,
    ) -> Result<(), Closed> {
        SeedProducer::release_held(self, operation, held).await
    }
    async fn final_staged(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
    ) -> Result<StagedInput, Closed> {
        SeedProducer::final_staged(self, operation, ledger).await
    }
    async fn apply_verified(&mut self, operation: &Operation) -> Outcome {
        SeedProducer::apply_verified(self, operation).await
    }
    async fn read_verified(&mut self, operation: &Operation) -> Result<Marker, Closed> {
        SeedProducer::read_verified(self, operation).await
    }
    async fn read_window(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
    ) -> Result<WindowConsistency, Closed> {
        self.read_seed_window(operation, ledger).await
    }
    async fn replay_window(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
        pin: Uuid,
    ) -> Result<(StagedInput, WindowConsistency), Closed> {
        self.resume_seed_window(operation, ledger, pin).await
    }
}

/// Why a seed step did not run or did not finish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SeedRefused {
    /// The seed operation, the target's `journal_meta.operation_id` and the
    /// final receipt do not name one operation.
    OperationMismatch,
    Closed(Closed),
}

impl From<Closed> for SeedRefused {
    fn from(reason: Closed) -> Self {
        Self::Closed(reason)
    }
}

/// The seed operation of the restore whose journal operation is `journal_operation`.
pub fn seed_operation(
    journal_operation: Uuid,
    target: Origin,
    scope: Scope,
    source: SourceContext,
) -> Operation {
    Operation {
        operation_id: journal_operation,
        target,
        scope,
        source,
    }
}

/// Before the reserve: capture the old source and hold its marker.
pub async fn hold(
    steps: &mut impl SeedSteps,
    operation: &Operation,
) -> Result<HeldSource, SeedRefused> {
    Ok(steps.hold_old_source(operation).await?)
}

/// The restore closed before the reserve: release the hold. A restore that
/// already reserved the target may not call this; the producer refuses.
pub async fn abandon(
    steps: &mut impl SeedSteps,
    operation: &Operation,
    held: &HeldSource,
) -> Result<(), SeedRefused> {
    Ok(steps.release_held(operation, held).await?)
}

/// After the target is active: stage the final input and apply it. An exact
/// retry after a crash answers the same verified marker.
pub async fn seed_target(
    steps: &mut impl SeedSteps,
    pins: &mut impl WindowPins,
    operation: &Operation,
    ledger: &FinalLedgerReceipt,
    journal_operation: Option<Uuid>,
) -> Result<Marker, SeedRefused> {
    if journal_operation != Some(operation.operation_id)
        || ledger.operation_id != operation.operation_id
    {
        return Err(SeedRefused::OperationMismatch);
    }
    operation.validate()?;
    ledger.cursor.validate()?;
    if ledger.target != operation.target
        || ledger.cursor.origin != operation.target
        || ledger.receipt_id.is_nil()
        || ledger.counts_sha256 == [0; 32]
    {
        return Err(Closed::FinalReceipt.into());
    }
    let (actual, pin) = if let Some(prior) = pins.read_pin(operation).await? {
        if prior.is_nil() {
            return Err(Closed::Conflict.into());
        }
        let (staged, proof) = steps.replay_window(operation, ledger, prior).await?;
        let expected = expected_marker(operation, ledger, &staged)?;
        if staged.marker != expected || window::validate(&proof, &staged, ledger)? != prior {
            return Err(Closed::Conflict.into());
        }
        (expected, prior)
    } else {
        let staged = steps.final_staged(operation, ledger).await?;
        let expected = expected_marker(operation, ledger, &staged)?;
        let applied = match steps.apply_verified(operation).await {
            Outcome::Verified(marker) | Outcome::AlreadyVerified(marker) => marker,
            Outcome::Closed(reason) => return Err(reason.into()),
        };
        if applied != expected {
            return Err(Closed::Conflict.into());
        }
        // A successful apply response is not a readback.
        let actual = steps.read_verified(operation).await?;
        if actual != expected {
            return Err(Closed::Conflict.into());
        }
        let proof = steps.read_window(operation, ledger).await?;
        let pin = window::validate(&proof, &staged, ledger)?;
        pins.publish_pin(operation, pin).await?;
        (actual, pin)
    };
    if pins.read_pin(operation).await? != Some(pin) {
        return Err(Closed::Conflict.into());
    }
    Ok(actual)
}

fn expected_marker(
    operation: &Operation,
    ledger: &FinalLedgerReceipt,
    staged: &StagedInput,
) -> Result<Marker, Closed> {
    let StagedInput {
        source,
        input,
        marker,
    } = staged;
    for (receipt, kind) in [
        (source, ArtifactKind::SeedSource),
        (input, ArtifactKind::SeedInput),
    ] {
        let env = &receipt.envelope;
        env.cursor.validate()?;
        if receipt.receipt_id.is_nil()
            || env.binding != operation.binding(kind)
            || env.row_count == 0
            || env.byte_count < env.row_count
            || env.byte_count > metrilark_ingestion::budget_sampler::seed::MAX_FILE_BYTES
            || env.sha256 == [0; 32]
        {
            return Err(Closed::Envelope);
        }
    }
    if source.receipt_id == input.receipt_id
        || source.envelope.cursor.origin != operation.source.cp_cursor.origin
        || marker.operation_id != operation.operation_id
        || marker.target != operation.target
        || marker.source_sha256 != source.envelope.sha256
        || marker.input_sha256 != input.envelope.sha256
        || marker.cut != input.envelope.cursor
        || marker.cut.origin != operation.target
        || marker.cut.position < ledger.cursor.position
        || marker.ledger_final_receipt_id != ledger.receipt_id
    {
        return Err(Closed::Conflict);
    }
    let mut marker = marker.clone();
    marker.verified = true;
    Ok(marker)
}

#[cfg(test)]
#[path = "seed_tests.rs"]
mod tests;
