//! The ledger cursor under `cp_failover`: its readback and the typed CAS of
//! `ledger_set_epoch` (3-03 S6). Crate-private: only the restore entrypoint
//! (`restore::core::rebase`) reaches it, after the ancestry check.

use super::FailoverError;
use metrilark_metering::restore_position::{JournalPos, RestoreOrigin};
use sqlx::Acquire;
use sqlx::PgPool;
use uuid::Uuid;

/// The singleton `ledger_cursor` as `cp_failover` may read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LedgerCursor {
    pub origin: RestoreOrigin,
    pub epoch: i32,
    pub position: Option<JournalPos>,
}

/// One rebase operation as stored, for an exact retry after a lost answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StoredOperation {
    pub expected: LedgerCursor,
    pub target: LedgerCursor,
}

/// The arguments of one `ledger_set_epoch` call.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EpochChange<'a> {
    pub operation_id: Uuid,
    pub expected: &'a LedgerCursor,
    pub target: &'a LedgerCursor,
    pub receipt_id: Uuid,
    pub receipt_sha256: &'a [u8; 32],
}

const OUT_OF_RANGE: FailoverError = FailoverError("ledger_position_out_of_range");

fn position(txid: Option<i64>, seq: Option<i64>) -> Result<Option<JournalPos>, FailoverError> {
    match (txid, seq) {
        (Some(txid), Some(seq)) => {
            let txid = u64::try_from(txid).map_err(|_| OUT_OF_RANGE)?;
            Ok(Some(JournalPos::new(txid, seq)))
        }
        (None, None) => Ok(None),
        _ => Err(OUT_OF_RANGE),
    }
}

fn columns(at: Option<JournalPos>) -> Result<(Option<i64>, Option<i64>), FailoverError> {
    match at {
        Some(at) => Ok((
            Some(i64::try_from(at.txid).map_err(|_| OUT_OF_RANGE)?),
            Some(at.seq),
        )),
        None => Ok((None, None)),
    }
}

fn cursor(
    dataset_id: Uuid,
    activation_id: Uuid,
    epoch: i32,
    txid: Option<i64>,
    seq: Option<i64>,
) -> Result<LedgerCursor, FailoverError> {
    Ok(LedgerCursor {
        origin: RestoreOrigin {
            dataset_id,
            activation_id,
        },
        epoch,
        position: position(txid, seq)?,
    })
}

pub(crate) async fn read_cursor(pool: &PgPool) -> Result<LedgerCursor, FailoverError> {
    let mut tx = pool.begin().await?;
    let current = read_cursor_in(&mut tx).await?;
    tx.commit().await?;
    Ok(current)
}

pub(in crate::restore) async fn read_cursor_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<LedgerCursor, FailoverError> {
    let row = sqlx::query!(
        "/*cp:failover_ledger_cursor*/ SELECT dataset_id,activation_id,epoch,txid,seq FROM public.ledger_cursor WHERE epoch>=0"
    )
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(FailoverError("ledger_cursor_missing"))?;
    cursor(
        row.dataset_id,
        row.activation_id,
        row.epoch,
        row.txid,
        row.seq,
    )
}

pub(crate) async fn stored_operation(
    pool: &PgPool,
    operation_id: Uuid,
) -> Result<Option<StoredOperation>, FailoverError> {
    let mut tx = pool.begin().await?;
    let op = stored_operation_in(&mut tx, operation_id).await?;
    tx.commit().await?;
    Ok(op)
}

pub(crate) async fn stored_operation_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    operation_id: Uuid,
) -> Result<Option<StoredOperation>, FailoverError> {
    let Some(row) = sqlx::query!(
        "/*cp:failover_ledger_rebase_operation*/ SELECT expected_dataset,expected_activation,expected_epoch,expected_txid,expected_seq,target_dataset,target_activation,target_epoch,target_txid,target_seq FROM public.ledger_rebase_operation WHERE operation_id=$1",
        operation_id
    )
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    Ok(Some(StoredOperation {
        expected: cursor(
            row.expected_dataset,
            row.expected_activation,
            row.expected_epoch,
            row.expected_txid,
            row.expected_seq,
        )?,
        target: cursor(
            row.target_dataset,
            row.target_activation,
            row.target_epoch,
            row.target_txid,
            row.target_seq,
        )?,
    }))
}

/// The typed CAS: the function checks `session_user`, the expected cursor
/// and an exact retry, writes the operation and its `operator_event`, and
/// leaves usage and the seal untouched.
pub(crate) async fn set_epoch(pool: &PgPool, change: EpochChange<'_>) -> Result<(), FailoverError> {
    let mut tx = pool.begin().await?;
    set_epoch_in(&mut tx, change).await?;
    tx.commit().await?;
    Ok(())
}

/// Only after proving the operation already exists. The original function
/// checks the restricted receipt columns without exposing them. Never
/// persist effects of the comparison or hold the cursor across a helper.
pub(crate) async fn compare_epoch(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    change: EpochChange<'_>,
) -> Result<(), FailoverError> {
    let mut comparison = tx.begin().await?;
    let result = set_epoch_in(&mut comparison, change).await;
    comparison.rollback().await?;
    result
}

pub(in crate::restore) async fn set_epoch_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    change: EpochChange<'_>,
) -> Result<(), FailoverError> {
    let (expected_txid, expected_seq) = columns(change.expected.position)?;
    let (target_txid, target_seq) = columns(change.target.position)?;
    sqlx::query!(
        "/*cp:failover_ledger_set_epoch*/ SELECT public.ledger_set_epoch($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
        change.operation_id,
        change.expected.origin.dataset_id,
        change.expected.origin.activation_id,
        change.expected.epoch,
        expected_txid,
        expected_seq,
        change.target.origin.dataset_id,
        change.target.origin.activation_id,
        change.target.epoch,
        target_txid,
        target_seq,
        change.receipt_id,
        &change.receipt_sha256[..]
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}
