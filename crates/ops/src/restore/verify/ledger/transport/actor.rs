//! Local actor boundary. The original status is held separately from the
//! paired artifact. A producer cannot attest its own pre-admission check.
use super::{
    Binding, Closed, Cursor, Inventory, LedgerSnapshot, Position, Sections, SeedStore,
    WindowConsistency, position, seed,
};
use seed::sink_actor::verification::Producers;
use seed::sink_actor::{gap::ReceiptRef, launch::Activation};
use std::future::Future;
use uuid::Uuid;

fn require_status(
    store: &SeedStore,
    binding: &Binding,
    status: &WindowConsistency,
) -> Result<(), Closed> {
    let op = binding.operation_id;
    let target = binding.target;
    match status {
        WindowConsistency::VerifiedSeed(seed) => {
            let pin = store.window_pin(op, target)?.ok_or(Closed::Partial)?;
            if pin != seed.marker_receipt_id {
                return Err(Closed::Conflict);
            }
        }
        WindowConsistency::NotApplicable(na) => {
            store.read_live(op, target, na.status_receipt_id)?;
        }
    }
    Ok(())
}

/// The fixed launcher supplies both peers only on first capture. The
/// inventory carries the verified status from the current sampler readback.
/// Retain the returned receipt independently before calling read_pinned.
pub async fn capture_pair<F>(
    store: &SeedStore,
    inventory: &Inventory,
    through: Option<Position>,
    launch: Option<impl FnOnce(Binding, Cursor) -> F>,
) -> Result<seed::Receipt, Closed>
where
    F: Future<Output = Result<Producers, Closed>>,
{
    let (binding, cut) = inventory.challenge(through)?;
    require_status(store, &binding, &inventory.window)?;
    let receipt = match launch {
        Some(start) => {
            store
                .capture_or_replay(&binding, cut, || start(binding.clone(), cut))
                .await?
        }
        None => store
            .verification_body(&binding, cut)?
            .ok_or(Closed::Partial)?
            .receipt()
            .clone(),
    };
    require_status(store, &binding, &inventory.window)?;
    Ok(receipt)
}

/// A promoted journal requires its committed seed marker. Unchanged
/// journals must also reopen their original source through LiveReplay.
pub fn read_pinned(
    store: &SeedStore,
    expected: &seed::Receipt,
    inventory: Inventory,
) -> Result<LedgerSnapshot, Closed> {
    if !matches!(inventory.window, WindowConsistency::VerifiedSeed(_)) {
        return Err(Closed::Provenance);
    }
    read_pair(store, expected, inventory)
}

/// Independent restore record, never reconstructed from the pair itself.
#[derive(Debug)]
pub struct LiveReplay<'a> {
    pub operation: &'a seed::Operation,
    pub exposure: ReceiptRef,
    pub status_pin: Uuid,
    pub receipt: &'a seed::Receipt,
}

impl LiveReplay<'_> {
    /// Validate the stored material without issuing a usable snapshot.
    /// This does not claim the running journal still matches.
    pub fn check_files(&self, store: &SeedStore, inventory: Inventory) -> Result<(), Closed> {
        self.checked_pair(store, inventory).map(drop)
    }

    fn checked_pair(
        &self,
        store: &SeedStore,
        inventory: Inventory,
    ) -> Result<LedgerSnapshot, Closed> {
        let op = self.operation;
        if self.receipt.envelope.cursor != op.source.frozen_cut
            || inventory.required_cut != op.source.frozen_cut.position.map(position)
            || !matches!(inventory.window, WindowConsistency::NotApplicable(_))
        {
            return Err(Closed::Provenance);
        }
        let snapshot = read_pair(store, self.receipt, inventory)?;
        let original = super::read_live_hours(
            store,
            op,
            self.exposure,
            self.status_pin,
            &snapshot.request,
            snapshot.cp_receipt.cut,
            &snapshot.window,
        )?;
        if snapshot.source != original {
            return Err(Closed::Conflict);
        }
        Ok(snapshot)
    }

    /// An exact retry reads no new billing or hourly data from either DB.
    /// Only the sampler's current status is read over a fresh connection.
    pub async fn read(
        &self,
        store: &SeedStore,
        inventory: Inventory,
        activation: Activation,
    ) -> Result<LedgerSnapshot, Closed> {
        crate::restore::services::confirm_live_window(
            store,
            self.operation,
            self.status_pin,
            &inventory.window,
            activation,
        )
        .await?;
        self.checked_pair(store, inventory)
    }
}

fn read_pair(
    store: &SeedStore,
    expected: &seed::Receipt,
    inventory: Inventory,
) -> Result<LedgerSnapshot, Closed> {
    let through = expected.envelope.cursor.position.map(position);
    let (binding, cut) = inventory.challenge(through)?;
    if expected.envelope.binding != binding
        || expected.envelope.cursor != cut
        || expected.receipt_id.is_nil()
    {
        return Err(Closed::Provenance);
    }
    require_status(store, &binding, &inventory.window)?;
    let mut body = store
        .verification_body(&binding, cut)?
        .ok_or(Closed::Partial)?;
    if body.receipt() != expected {
        return Err(Closed::Provenance);
    }
    let mut sections = Sections::default();
    while let Some(page) = body.next_page()? {
        for part in page {
            sections.push(part, &binding, cut)?;
        }
    }
    let snapshot = sections.finish(inventory, through)?;
    require_status(store, &binding, &snapshot.window)?;
    Ok(snapshot)
}
