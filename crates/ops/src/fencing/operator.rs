//! The operator failover of a journal (ADR-0001 §4 steps 3–11, §4а) on the
//! shared 4-07 core. The order is fixed:
//!
//! 1. durable `consuming` of the candidate's host record;
//! 2. hold of the old seed source (step 7), before anything is reserved;
//! 3. provider fence of the old writer, drain of every SQL writer;
//! 4. physical promotion by the local actor (never SQL `pg_promote`);
//! 5. the full post-promotion proof: above the cap the restore is CLOSED,
//!    before reserve, publish and admission;
//! 6. the `budget_sampler` session closes (`reserve_generation` refuses
//!    while one is connected), then reserve → CP readback → publish;
//! 7. ledger restore, final seed with its verified marker, admission.
//!
//! A CLOSED verdict between the hold and the reserve commit releases the
//! hold, so the old source counts again (decision 2026-12-17 (5)); after
//! the reserve the hold is the target's and stays. Every outside call has
//! a deadline ([`Deadlines`]); past it the step reads back or runs again. A retry of the same operation
//! resumes: every step reads back before it writes.

use std::future::Future;

use metrilark_ingestion::budget_sampler::seed::{
    Closed, FinalLedgerReceipt, HeldSource, Marker, Operation,
};
use serde_json::Value;
use uuid::Uuid;

use super::evidence::{Certificate, reserve_evidence};
use super::provider::{ProviderFence, fence_holds, fence_writer};
use super::{Deadlines, Stopped, drain};
use crate::restore::core::allocator::{self, ControlPlaneReadback, JournalPrimary};
use crate::restore::core::host_record::{HostRecord, HostRecords, RecordLock};
use crate::restore::core::promote_actor::{
    FrozenCandidate, LocalActor, Preconditions, PromotionReceipt, promote,
};
use crate::restore::core::seed::{self, SeedSteps, WindowPins};

/// The seed producer of the restore, with its `budget_sampler` session.
pub trait SeedSession: SeedSteps {
    /// Synchronously invalidate every transport after a cancelled call.
    fn discard_session(&mut self);
    /// Disconnects the session; the next seed step connects again.
    fn close_session(&mut self) -> impl Future<Output = Result<(), Closed>> + Send;
}

// A cancelled future may leave a transaction between DELETE and INSERT.
// Invalidate the whole session even if the caller drops the outer future.
struct ActiveSeed<'a, S: SeedSession> {
    session: &'a mut S,
    closed: bool,
}
impl<S: SeedSession> Drop for ActiveSeed<'_, S> {
    fn drop(&mut self) {
        if !self.closed {
            self.session.discard_session();
        }
    }
}

/// Captures, copies outside PGDATA and reads back the full post-promotion
/// proof of the promoted candidate (risk 2-18). Above a cap or without
/// space it answers `Closed::Cap`, never a partial proof.
pub trait PromotionProof {
    fn capture(
        &mut self,
        operation: &Operation,
        promotion: &PromotionReceipt,
    ) -> impl Future<Output = Result<Certificate, Closed>> + Send;
}

/// The steps after publish that are not the journal's.
pub trait AfterPublish: WindowPins {
    /// Ledger restore 9 (/10) on the control plane; its final receipt.
    fn ledger_restore(
        &mut self,
        operation: &Operation,
    ) -> impl Future<Output = Result<FinalLedgerReceipt, Stopped>> + Send;
    /// Step 11: admission opens only with the verified seed marker.
    fn open_admission(
        &mut self,
        marker: &Marker,
    ) -> impl Future<Output = Result<(), Stopped>> + Send;
}

/// Everything on the operator's side of a failover.
pub trait OperatorSide:
    ProviderFence + drain::Writers + PromotionProof + AfterPublish + ControlPlaneReadback
{
}

impl<T> OperatorSide for T where
    T: ProviderFence + drain::Writers + PromotionProof + AfterPublish + ControlPlaneReadback
{
}

/// The adapters one failover runs through.
#[derive(Debug)]
pub struct Sides<'a, J, A, S, O> {
    pub journal: &'a mut J,
    pub actor: &'a mut A,
    pub seed: &'a mut S,
    pub operator: &'a mut O,
}

/// One failover operation.
#[derive(Debug)]
pub struct Failover<'a, R = RecordLock> {
    pub operation: Uuid,
    /// The candidate's host record, locked for the whole operation.
    pub record: &'a R,
    /// The host record of the writer to fence.
    pub old_writer: &'a HostRecord,
    pub frozen: &'a FrozenCandidate,
    /// The seed operation; its id is the journal operation.
    pub seed: &'a Operation,
    pub deadlines: Deadlines,
}

// By hand: a derive would ask `R: Copy` of the record behind the reference.
impl<R> Clone for Failover<'_, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<R> Copy for Failover<'_, R> {}

/// Runs or resumes the failover; returns the verified seed marker that
/// admission opened with.
pub async fn failover<J, A, S, O>(
    sides: Sides<'_, J, A, S, O>,
    plan: &Failover<'_, impl HostRecords>,
) -> Result<Marker, Stopped>
where
    J: JournalPrimary,
    A: LocalActor,
    S: SeedSession,
    O: OperatorSide,
{
    if plan.seed.operation_id != plan.operation {
        return Err(Stopped::Closed("seed_operation_mismatch"));
    }
    let Sides {
        journal,
        actor,
        seed,
        operator,
    } = sides;
    let mut active = ActiveSeed {
        session: seed,
        closed: false,
    };
    let seed = &mut *active.session;
    // Once reserved, the meta names this operation and `allocate` resumes
    // without reserving again, so no evidence is needed.
    if journal.meta().await?.operation == Some(plan.operation) {
        allocator::allocate(journal, operator, plan.record, &Value::Null).await?;
    } else {
        let (held, evidence) = before_reserve(journal, actor, seed, operator, plan).await?;
        if let Err(stopped) = reserve(journal, seed, operator, plan, &evidence).await {
            return Err(release_unless_reserved(journal, seed, plan, &held, stopped).await);
        }
    }
    let journal_operation = journal.meta().await?.operation;
    let ledger = operator.ledger_restore(plan.seed).await?;
    let marker = tokio::time::timeout(
        plan.deadlines.capture,
        seed::seed_target(seed, operator, plan.seed, &ledger, journal_operation),
    )
    .await
    .map_err(|_| Stopped::Retry("seed_readback_timeout"))??;
    tokio::time::timeout(plan.deadlines.readback, seed.close_session())
        .await
        .map_err(|_| Stopped::Retry("seed_session_close_timeout"))??;
    active.closed = true;
    // A resumed run proved the fence in an earlier process: prove it again.
    fence_holds(
        operator,
        plan.old_writer.slot,
        plan.operation,
        &plan.deadlines,
    )
    .await?;
    operator.open_admission(&marker).await?;
    Ok(marker)
}

/// Steps 1–5; returns the hold and the reserve evidence.
async fn before_reserve<J, A, S, O>(
    journal: &mut J,
    actor: &mut A,
    seed: &mut S,
    operator: &mut O,
    plan: &Failover<'_, impl HostRecords>,
) -> Result<(HeldSource, Value), Stopped>
where
    J: JournalPrimary,
    A: LocalActor,
    S: SeedSession,
    O: OperatorSide,
{
    let consuming = allocator::consume(journal, plan.record, plan.operation).await?;
    // A capture refused inside the hold holds nothing: CLOSED as it is.
    let held = seed::hold(seed, plan.seed).await?;
    match promote_and_prove(actor, operator, &consuming, plan).await {
        Ok(evidence) => Ok((held, evidence)),
        Err(stopped) if stopped.is_closed() => Err(release(seed, plan, &held, stopped).await),
        Err(stopped) => Err(stopped),
    }
}

/// Step 6: the sampler session closes, then reserve → CP readback → publish.
async fn reserve<J, S, O>(
    journal: &mut J,
    seed: &mut S,
    operator: &mut O,
    plan: &Failover<'_, impl HostRecords>,
    evidence: &Value,
) -> Result<(), Stopped>
where
    J: JournalPrimary,
    S: SeedSession,
    O: OperatorSide,
{
    seed.close_session().await?;
    allocator::allocate(journal, operator, plan.record, evidence).await?;
    Ok(())
}

/// A CLOSED verdict before the reserve committed releases the hold; once
/// the meta names this operation the hold is the target's and stays. When
/// the meta cannot be read nothing is known: keep the hold, run again.
async fn release_unless_reserved(
    journal: &mut impl JournalPrimary,
    seed: &mut impl SeedSession,
    plan: &Failover<'_, impl HostRecords>,
    held: &HeldSource,
    stopped: Stopped,
) -> Stopped {
    if !stopped.is_closed() {
        return stopped;
    }
    match journal.meta().await {
        Ok(meta) if meta.operation == Some(plan.operation) => stopped,
        Ok(_) => release(seed, plan, held, stopped).await,
        Err(error) => error.into(),
    }
}

/// Releases the hold and keeps the verdict that closed the operation. A
/// failed release is logged: a run of the same operation reaches the same
/// verdict and releases again.
async fn release(
    seed: &mut impl SeedSession,
    plan: &Failover<'_, impl HostRecords>,
    held: &HeldSource,
    stopped: Stopped,
) -> Stopped {
    if let Err(refused) = seed::abandon(seed, plan.seed, held).await {
        tracing::warn!(
            code = "failover_hold_release_failed",
            closed = ?stopped,
            release = ?refused,
            "failover closed and the old source is still held"
        );
    }
    stopped
}

async fn promote_and_prove(
    actor: &mut impl LocalActor,
    operator: &mut impl OperatorSide,
    consuming: &HostRecord,
    plan: &Failover<'_, impl HostRecords>,
) -> Result<Value, Stopped> {
    let deadlines = &plan.deadlines;
    let fence = fence_writer(
        operator,
        plan.old_writer,
        consuming.slot,
        plan.operation,
        None,
        deadlines,
    )
    .await?;
    let drained = drain::drain(operator, plan.operation, deadlines).await?;
    let promotion = promote(
        actor,
        Preconditions {
            record: consuming,
            operation: plan.operation,
            fence: Some(&fence),
            drain: Some(&drained),
            frozen: plan.frozen,
        },
    )
    .await?;
    let certificate =
        tokio::time::timeout(deadlines.capture, operator.capture(plan.seed, &promotion))
            .await
            .map_err(|_| Stopped::Retry("proof_capture_timeout"))??;
    // The cap is bytes, whatever the adapter answered.
    if !certificate.within_cap() {
        return Err(Stopped::Seed(Closed::Cap));
    }
    certificate.check_shape().map_err(Stopped::Closed)?;
    Ok(reserve_evidence(&promotion, &certificate))
}

#[cfg(test)]
#[path = "operator_tests.rs"]
mod tests;
