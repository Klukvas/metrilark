//! Local implementation for the worker-side end of a seed invocation.
//! The operator process does not load the worker's database credentials.
use super::operator::SeedSession;
use crate::restore::core::seed::SeedSteps;
use metrilark_ingestion::budget_sampler::seed::{
    Closed, FinalLedgerReceipt, HeldSource, Marker, Operation, Outcome, StagedInput, WorkerSeed,
};
use metrilark_metering::WindowConsistency;
use uuid::Uuid;

impl SeedSession for WorkerSeed {
    fn discard_session(&mut self) {
        self.discard();
    }

    async fn close_session(&mut self) -> Result<(), Closed> {
        self.close().await
    }
}

impl SeedSteps for WorkerSeed {
    async fn hold_old_source(&mut self, operation: &Operation) -> Result<HeldSource, Closed> {
        self.producer(operation)
            .await?
            .hold_old_source(operation)
            .await
    }

    async fn release_held(
        &mut self,
        operation: &Operation,
        held: &HeldSource,
    ) -> Result<(), Closed> {
        self.producer(operation)
            .await?
            .release_held(operation, held)
            .await
    }

    async fn final_staged(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
    ) -> Result<StagedInput, Closed> {
        self.producer(operation)
            .await?
            .final_staged(operation, ledger)
            .await
    }

    async fn apply_verified(&mut self, operation: &Operation) -> Outcome {
        match self.producer(operation).await {
            Ok(session) => session.apply_verified(operation).await,
            Err(error) => Outcome::Closed(error),
        }
    }

    async fn read_verified(&mut self, operation: &Operation) -> Result<Marker, Closed> {
        self.producer(operation)
            .await?
            .read_verified(operation)
            .await
    }

    async fn read_window(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
    ) -> Result<WindowConsistency, Closed> {
        self.producer(operation)
            .await?
            .read_seed_window(operation, ledger)
            .await
    }

    async fn replay_window(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
        pin: Uuid,
    ) -> Result<(StagedInput, WindowConsistency), Closed> {
        self.replay(operation, ledger, pin).await
    }
}
