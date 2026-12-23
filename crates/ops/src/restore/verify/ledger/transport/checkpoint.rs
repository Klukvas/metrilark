//! Compact operation record kept separately from both actor sections.
//! The audit store must retain its original pin. A lost pin cannot be
//! recreated by re-reading an existing pair.
use super::{Closed, Inventory, LedgerSnapshot, LiveReplay, SeedStore, seed};
use metrilark_ingestion::journal_readback::{derived_uuid, hex};
use seed::sink_actor::{gap::ReceiptRef, launch::Activation};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const LIMIT: usize = 16 * 1024;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    operation: seed::Operation,
    exposure: ReceiptRef,
    status: Uuid,
    scope: [u8; 32],
    pair: seed::Receipt,
}

/// Produced on initial capture or decoded using the independent audit pin.
/// No private files, credentials, counters, rows or service options.
#[derive(Debug, PartialEq, Eq)]
pub struct LiveCheckpoint(Record);

fn reference(bytes: &[u8]) -> ReceiptRef {
    let sha256: [u8; 32] = Sha256::new()
        .chain_update(b"metrilark-live-pair-v1\0")
        .chain_update(bytes)
        .finalize()
        .into();
    ReceiptRef {
        id: derived_uuid("metrilark-live-pair-v1", &[&hex(&sha256)]),
        sha256,
    }
}

impl LiveReplay<'_> {
    pub(crate) fn checkpoint(
        &self,
        store: &SeedStore,
        inventory: Inventory,
    ) -> Result<LiveCheckpoint, Closed> {
        let scope = inventory.scope_pin;
        self.check_files(store, inventory)?;
        Ok(LiveCheckpoint(Record {
            version: 1,
            operation: self.operation.clone(),
            exposure: self.exposure,
            status: self.status_pin,
            scope,
            pair: self.receipt.clone(),
        }))
    }
}

impl LiveCheckpoint {
    pub(crate) fn pair(&self) -> &seed::Receipt {
        &self.0.pair
    }

    pub fn encode(&self) -> Result<(Vec<u8>, ReceiptRef), Closed> {
        let bytes = serde_json::to_vec(&self.0).map_err(|_| Closed::Envelope)?;
        if bytes.len() > LIMIT {
            return Err(Closed::Cap);
        }
        let pin = reference(&bytes);
        Ok((bytes, pin))
    }

    /// The caller loads the pin, original operation and source references
    /// from the matching restore, never from untrusted operator arguments.
    pub fn resume(
        bytes: &[u8],
        pin: ReceiptRef,
        op: &seed::Operation,
        exposure: ReceiptRef,
        status: Uuid,
        scope: [u8; 32],
    ) -> Result<Self, Closed> {
        if bytes.len() > LIMIT {
            return Err(Closed::Cap);
        }
        if reference(bytes) != pin {
            return Err(Closed::Conflict);
        }
        let record: Record = serde_json::from_slice(bytes).map_err(|_| Closed::Envelope)?;
        if record.version != 1
            || serde_json::to_vec(&record).map_err(|_| Closed::Envelope)? != bytes
        {
            return Err(Closed::Envelope);
        }
        if !op.unchanged_journal()?
            || &record.operation != op
            || exposure.id.is_nil()
            || exposure.sha256 == [0; 32]
            || record.exposure != exposure
            || status.is_nil()
            || op.live_window_reference(op.source.frozen_cut)? != Some(status)
            || record.status != status
            || scope == [0; 32]
            || record.scope != scope
            || record.pair.receipt_id.is_nil()
            || record.pair.envelope.binding != op.binding(seed::ArtifactKind::SeedVerification)
            || record.pair.envelope.cursor != op.source.frozen_cut
            || op
                .source
                .frozen_cut
                .position
                .is_none_or(|p| p.txid > i64::MAX as u64)
            || record.pair.envelope.row_count == 0
            || record.pair.envelope.row_count > record.pair.envelope.byte_count
            || record.pair.envelope.byte_count > seed::MAX_FILE_BYTES
            || record.pair.envelope.sha256 == [0; 32]
        {
            return Err(Closed::Provenance);
        }
        Ok(Self(record))
    }

    /// A valid audit record alone never releases a snapshot.
    pub async fn read(
        &self,
        store: &SeedStore,
        inventory: Inventory,
        activation: Activation,
    ) -> Result<LedgerSnapshot, Closed> {
        if inventory.scope_pin != self.0.scope {
            return Err(Closed::Conflict);
        }
        LiveReplay {
            operation: &self.0.operation,
            exposure: self.0.exposure,
            status_pin: self.0.status,
            receipt: &self.0.pair,
        }
        .read(store, inventory, activation)
        .await
    }
}

#[cfg(test)]
mod tests;
