//! The independent actor records the comparison before admission. Only this
//! channel may supply the receipt for an exact retry.
use super::{Closed, FinalLedgerReceipt, Future, Operation, StagedInput, Uuid, WindowConsistency};
use metrilark_ingestion::budget_sampler::seed::sink_actor::SeedStore;
use metrilark_metering::{OrganizationScope, accept_verified_seed};

pub trait WindowPins {
    /// None means no attempt. A partial write is an error.
    fn read_pin(
        &mut self,
        operation: &Operation,
    ) -> impl Future<Output = Result<Option<Uuid>, Closed>> + Send;
    /// Store once. A new value must never replace a previous receipt.
    fn publish_pin(
        &mut self,
        operation: &Operation,
        pin: Uuid,
    ) -> impl Future<Output = Result<(), Closed>> + Send;
}

// Only the local actor opens this store. The producer receives neither
// the store path nor filesystem access.
impl WindowPins for SeedStore {
    async fn read_pin(&mut self, operation: &Operation) -> Result<Option<Uuid>, Closed> {
        self.window_pin(operation.operation_id, operation.target)
    }
    async fn publish_pin(&mut self, operation: &Operation, pin: Uuid) -> Result<(), Closed> {
        self.pin_window(operation.operation_id, operation.target, pin)
    }
}

pub(super) fn validate(
    proof: &WindowConsistency,
    staged: &StagedInput,
    ledger: &FinalLedgerReceipt,
) -> Result<Uuid, Closed> {
    let WindowConsistency::VerifiedSeed(seed) = proof else {
        return Err(Closed::Provenance);
    };
    let marker = &staged.marker;
    let cut = marker.cut.position;
    if seed.operation_id != marker.operation_id
        || seed.target.dataset_id != marker.target.dataset_id
        || seed.target.activation_id != marker.target.activation_id
        || seed.target.epoch != marker.target.epoch
        || seed.seed_receipt_id != staged.source.receipt_id
        || seed.input_receipt_id != staged.input.receipt_id
        || seed.marker_receipt_id.is_nil()
        || seed.cp_snapshot_hash != ledger.counts_sha256
        || seed.cut_txid != cut.map(|p| p.txid)
        || seed.cut_seq != cut.map(|p| p.seq)
        || seed.organization_scope != OrganizationScope::All
        || accept_verified_seed(seed).is_err()
    {
        return Err(Closed::Conflict);
    }
    Ok(seed.marker_receipt_id)
}
