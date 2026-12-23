//! [`Journal`] over the journal's `failover` login (4-07 S4 grants): the
//! maintenance pause and the registry cursor come from
//! [`crate::restore::journal`]. The hand-off of steps 7–9 (allocator, CP
//! ledger CAS, mirrors, publish, ledger restore, final seed) is the
//! operator procedure of 4-08 S19 (`fencing::operator`) once its adapters
//! exist; until then [`Journal::ready`] refuses, so no run starts that could
//! only stop at step 8.

use super::{Journal, PortError};
use crate::restore::core::matrix::Admission;
use crate::restore::core::promote_actor::PromotionReceipt;
use crate::restore::journal::{cursors, mirror};
use sqlx::PgPool;
use uuid::Uuid;

/// The journal's `failover` pool; the caller owns the login.
#[derive(Debug, Clone)]
pub struct JournalLogin {
    pool: PgPool,
}

impl JournalLogin {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }
}

const HAND_OFF_MISSING: PortError = PortError("journal_handoff_adapter_missing");

impl Journal for JournalLogin {
    fn ready(&self) -> Result<(), PortError> {
        Err(HAND_OFF_MISSING)
    }

    async fn pause_maintenance(&mut self, reason: &str) -> Result<bool, PortError> {
        mirror::pause_maintenance(&self.pool, reason)
            .await
            .map_err(|_| PortError("journal_maint_pause_failed"))
    }

    async fn registry_seq(&mut self) -> Result<i64, PortError> {
        let snapshot = cursors::snapshot(&self.pool)
            .await
            .map_err(|error| PortError(error.0))?;
        Ok(snapshot.cursor.registry_seq)
    }

    async fn hand_off(
        &mut self,
        _operation: Uuid,
        _promoted: &PromotionReceipt,
    ) -> Result<Admission, PortError> {
        Err(HAND_OFF_MISSING)
    }
}
