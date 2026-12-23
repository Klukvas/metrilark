//! Reads under `cp_restore` (data-model, ADR-0008 п. 10, п. 14). For now the
//! ledger cursor a backup manifest records (4-07 S7); the restore steps that
//! load the ledger archive and restore lost hours are in [`ledger`] (S16);
//! the floors and `data_gaps` of `ch restore` are in [`ch_steps`] (S21);
//! the frozen digests and floors `restore verify` checks are in
//! [`verify`] (S23a).
pub mod ch_steps;
pub mod ledger;
pub mod verify;

pub use verify::{ProjectFloors, StoredDigest};

use metrilark_processing::sqlx_error_class;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

/// The ledger cursor at the time of a copy (ADR-0008 п. 10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerCursorSnapshot {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
    pub txid: Option<i64>,
    pub seq: Option<i64>,
    pub sealed_until: Option<chrono::DateTime<chrono::Utc>>,
}

/// The deletion registry's and lifecycle's positions at the time of a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryMaximums {
    pub registry_seq: Option<i64>,
    pub lifecycle_seq: Option<i64>,
}

/// One `cp_restore` pool; the caller owns the login.
#[derive(Debug, Clone)]
pub struct RestoreReader {
    pool: PgPool,
}

/// A failed read; a refused grant is `db_permission_denied`.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("cp_restore read: {0}")]
pub struct RestoreReadError(pub &'static str);

impl From<sqlx::Error> for RestoreReadError {
    fn from(error: sqlx::Error) -> Self {
        Self(sqlx_error_class(&error))
    }
}

impl RestoreReader {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// `None` before the ledger has a cursor.
    pub async fn ledger_cursor(&self) -> Result<Option<LedgerCursorSnapshot>, RestoreReadError> {
        let row = sqlx::query!(
            "/*cp:restore_manifest_ledger_cursor*/ SELECT dataset_id,activation_id,epoch,txid,seq,sealed_until FROM public.ledger_cursor WHERE epoch>=0"
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| LedgerCursorSnapshot {
            dataset_id: row.dataset_id,
            activation_id: row.activation_id,
            epoch: row.epoch,
            txid: row.txid,
            seq: row.seq,
            sealed_until: row.sealed_until,
        }))
    }

    /// The newest `deletion_registry.registry_seq` and
    /// `lifecycle_event.lifecycle_seq` (4-07 S7b); `None` for an empty table.
    pub async fn registry_maximums(&self) -> Result<RegistryMaximums, RestoreReadError> {
        let registry = sqlx::query!(
            "/*cp:restore_manifest_registry_seq*/ SELECT registry_seq FROM public.deletion_registry WHERE registry_seq>=1 ORDER BY registry_seq DESC LIMIT 1"
        )
        .fetch_optional(&self.pool)
        .await?;
        let lifecycle = sqlx::query!(
            "/*cp:restore_manifest_lifecycle_seq*/ SELECT lifecycle_seq FROM public.lifecycle_event WHERE lifecycle_seq>=1 ORDER BY lifecycle_seq DESC LIMIT 1"
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(RegistryMaximums {
            registry_seq: registry.map(|row| row.registry_seq),
            lifecycle_seq: lifecycle.map(|row| row.lifecycle_seq),
        })
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }
}
