//! The journal positions a backup manifest records (ADR-0008 п. 10, 4-07
//! S7): `journal_meta`, `journal_cursor` with `registry_seq` and its exact
//! provenance, the oldest event position and the ledger mirror. Read as
//! `failover` in one REPEATABLE READ transaction; only S4's SELECT grants.
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalPosition {
    pub txid: u64,
    pub seq: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalMetaSnapshot {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
    pub generation: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalCursorSnapshot {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
    pub position: Option<JournalPosition>,
    pub registry_seq: i64,
    pub certificate_kind: String,
    pub processed_until: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerPositionSnapshot {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
    pub position: Option<JournalPosition>,
    pub at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalSnapshot {
    pub meta: JournalMetaSnapshot,
    pub cursor: JournalCursorSnapshot,
    /// The oldest event still in the journal; `None` when it is empty.
    pub oldest: Option<JournalPosition>,
    pub ledger_position: Option<LedgerPositionSnapshot>,
}

/// A failed read: a database class or a value outside its type.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("journal read: {0}")]
pub struct JournalReadError(pub &'static str);

impl From<sqlx::Error> for JournalReadError {
    fn from(error: sqlx::Error) -> Self {
        Self(metrilark_processing::sqlx_error_class(&error))
    }
}

/// One consistent snapshot of the journal positions.
pub async fn snapshot(journal: &PgPool) -> Result<JournalSnapshot, JournalReadError> {
    let mut tx = journal.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let meta = sqlx::query("SELECT dataset_id, activation_id, epoch, generation FROM journal.journal_meta WHERE singleton")
        .fetch_one(&mut *tx)
        .await?;
    let cursor = sqlx::query("SELECT dataset_id, activation_id, epoch, txid::text, seq, registry_seq, certificate_kind, processed_until FROM journal.journal_cursor WHERE singleton")
        .fetch_one(&mut *tx)
        .await?;
    let oldest =
        sqlx::query("SELECT txid::text, seq FROM journal.event ORDER BY txid, seq LIMIT 1")
            .fetch_optional(&mut *tx)
            .await?;
    let ledger = sqlx::query("SELECT dataset_id, activation_id, epoch, txid::text, seq, at FROM journal.ledger_position WHERE singleton")
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(JournalSnapshot {
        meta: JournalMetaSnapshot {
            dataset_id: meta.try_get(0)?,
            activation_id: meta.try_get(1)?,
            epoch: meta.try_get(2)?,
            generation: meta.try_get(3)?,
        },
        cursor: cursor_snapshot(&cursor)?,
        oldest: oldest
            .as_ref()
            .map(|row| position(row, 0, 1))
            .transpose()?
            .flatten(),
        ledger_position: ledger.as_ref().map(ledger_snapshot).transpose()?,
    })
}

fn cursor_snapshot(row: &PgRow) -> Result<JournalCursorSnapshot, JournalReadError> {
    Ok(JournalCursorSnapshot {
        dataset_id: row.try_get(0)?,
        activation_id: row.try_get(1)?,
        epoch: row.try_get(2)?,
        position: position(row, 3, 4)?,
        registry_seq: row.try_get(5)?,
        certificate_kind: row.try_get(6)?,
        processed_until: row.try_get(7)?,
    })
}

fn ledger_snapshot(row: &PgRow) -> Result<LedgerPositionSnapshot, JournalReadError> {
    Ok(LedgerPositionSnapshot {
        dataset_id: row.try_get(0)?,
        activation_id: row.try_get(1)?,
        epoch: row.try_get(2)?,
        position: position(row, 3, 4)?,
        at: row.try_get(5)?,
    })
}

/// `xid8` travels as text: u64 does not fit a signed column type.
fn position(
    row: &PgRow,
    txid: usize,
    seq: usize,
) -> Result<Option<JournalPosition>, JournalReadError> {
    let text: Option<String> = row.try_get(txid)?;
    let seq: Option<i64> = row.try_get(seq)?;
    match (text, seq) {
        (Some(text), Some(seq)) => text
            .parse()
            .map(|txid| Some(JournalPosition { txid, seq }))
            .map_err(|_| JournalReadError("journal_position_out_of_range")),
        (None, None) => Ok(None),
        _ => Err(JournalReadError("journal_position_half_null")),
    }
}
