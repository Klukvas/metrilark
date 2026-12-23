//! The final CP snapshot is read completely, checked and buffered before the
//! create-once `seed_input` slot is touched. A CP failure up to that point is
//! retried every ten seconds; only the one complete snapshot is ever used.
use super::control::{
    CP_MAX_ATTEMPTS, CP_READ_TIMEOUT, CP_RETRY_INTERVAL, CP_WAIT_PAGE_AFTER, SeedControlPlane,
    bounded,
};
use super::stream::{Record, encode};
use super::types::{Closed, FinalLedgerReceipt, LedgerRow, MAX_FILE_BYTES, SeedEvent};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

/// The checked CP rows and their encoded size, counted against one file.
/// Typed rows, not `Record`s: a row is a fraction of the largest record.
#[derive(Debug)]
pub(crate) struct LedgerImage {
    pub rows: VecDeque<LedgerRow>,
    pub bytes: u64,
}

pub(crate) async fn fetch_ledger<C: SeedControlPlane>(
    cp: &mut C,
    ledger: &FinalLedgerReceipt,
    events: &mut (dyn FnMut(SeedEvent) + Send),
) -> Result<LedgerImage, Closed> {
    // Keep the complete retry future alive when the single paging deadline
    // fires: neither an in-flight snapshot nor its backoff may be restarted.
    let fetch = fetch_attempts(cp, ledger);
    tokio::pin!(fetch);
    tokio::select! {
        biased;
        _ = tokio::time::sleep(CP_WAIT_PAGE_AFTER) => {
            events(SeedEvent::CpWaitingTooLong);
            fetch.await
        }
        result = &mut fetch => result,
    }
}

async fn fetch_attempts<C: SeedControlPlane>(
    cp: &mut C,
    ledger: &FinalLedgerReceipt,
) -> Result<LedgerImage, Closed> {
    for attempt in 1..=CP_MAX_ATTEMPTS {
        let result = match bounded(CP_RETRY_INTERVAL, cp.ready()).await {
            Ok(()) => snapshot(cp, ledger).await,
            Err(error) => Err(error),
        };
        // No CP session survives an attempt: a refusal in the middle of the
        // cursor must not hold its snapshot until the producer ends.
        cp.release();
        match result {
            Err(Closed::CpUnavailable) => {
                if attempt < CP_MAX_ATTEMPTS {
                    tokio::time::sleep(CP_RETRY_INTERVAL).await;
                }
            }
            other => return other,
        }
    }
    Err(Closed::CpRetriesExhausted)
}

async fn snapshot<C: SeedControlPlane>(
    cp: &mut C,
    ledger: &FinalLedgerReceipt,
) -> Result<LedgerImage, Closed> {
    bounded(CP_READ_TIMEOUT, cp.start(ledger.cursor)).await?;
    let mut digest = Sha256::new();
    let mut image = LedgerImage {
        rows: VecDeque::new(),
        bytes: 0,
    };
    while let Some(row) = bounded(CP_READ_TIMEOUT, cp.next()).await? {
        row.validate()?;
        let encoded = encode(&Record::Ledger { row: row.clone() })?;
        image.bytes = add_bytes(image.bytes, encoded.len())?;
        digest.update(&encoded);
        image.rows.push_back(row);
    }
    let actual: [u8; 32] = digest.finalize().into();
    if actual != ledger.counts_sha256 {
        return Err(Closed::FinalReceipt);
    }
    Ok(image)
}

/// Everything buffered for one input stays within one artifact file.
pub(crate) fn add_bytes(total: u64, more: usize) -> Result<u64, Closed> {
    u64::try_from(more)
        .ok()
        .and_then(|more| total.checked_add(more))
        .filter(|sum| *sum <= MAX_FILE_BYTES)
        .ok_or(Closed::InputTooLarge)
}
