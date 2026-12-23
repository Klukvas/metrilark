//! The processing cursor rollback of an analytics restore (ADR-0006 §10
//! step 4, 4-07 S23b) under the journal `failover` login.
//!
//! The worker's leader key (10601, 1) is shared with `failover` through
//! `processing_leader_try_failover()`, so a worker that runs keeps the lock
//! and the rollback is refused: the cursor is written only while nobody else
//! processes. The lock is the session's and `failover` has no release, so
//! [`CursorLead`] owns one detached connection and ends it to free the key.
//!
//! `failover` may update only the columns of the restore set (policy,
//! migrations 202612160002 and 202612170001); `last_cycle_id`,
//! `input_sha256` and `registry_seq` stay as the worker left them. The
//! decision is `restore::cursor_decision`; this module only reads the facts
//! and writes the target.
//!
//! The write also needs journal maintenance paused (`maint_paused_at`, step
//! 1): cleanup picks the hours it detaches by the cursor under its own key,
//! so a cleanup that judged by the old cursor could detach an hour the
//! rollback makes unprocessed again. The pause row is share-locked in the
//! write's transaction, as the ledger mirror does.
//!
//! The pause alone does not cover an hour cleanup staged before it: staging
//! commits on its own, the detach runs outside any transaction and the drop
//! comes in a later one, which a pause turns into `paused` and every later
//! tick skips. That leaf stays out of `journal.event` for the whole restore,
//! so the worker could not replay its events and, once unpaused, the drop
//! would judge it by the replayed cursor. The rollback is refused while the
//! staged leaf exists at all (attached, detach pending or detached).
//!
//! Every literal is registered in `journal_policy.json` `restore_queries`.

use crate::restore::cursor_decision::{CursorTarget, JournalFacts};
use metrilark_processing::{JournalPos, RestoreOrigin};
use sqlx::Connection;
use sqlx::PgConnection;
use sqlx::PgPool;
use sqlx::Row;
use sqlx::postgres::PgRow;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RollbackError {
    /// Another session leads the processing key: the worker must be stopped.
    #[error("the processing leader key is held by another session")]
    WorkerRunning,
    /// `maint_paused_at` is NULL: cleanup may race the write. The CLI pauses
    /// in step 1.
    #[error("journal maintenance is not paused")]
    MaintenanceNotPaused,
    /// Cleanup staged an event hour before the pause and has not dropped it:
    /// its events are outside `journal.event` and a replay would miss them.
    #[error("journal cleanup holds a staged event hour")]
    CleanupStaged,
    #[error("journal facts changed during rollback")]
    FactsChanged,
    #[error("journal cursor row is missing")]
    CursorMissing,
    #[error("journal value outside its type: {0}")]
    OutOfRange(&'static str),
    #[error("journal rollback: {0}")]
    Database(#[from] sqlx::Error),
}

impl RollbackError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::WorkerRunning => "restore_worker_running",
            Self::MaintenanceNotPaused => "journal_maintenance_not_paused",
            Self::CleanupStaged => "journal_cleanup_staged",
            Self::CursorMissing => "journal_cursor_missing",
            Self::FactsChanged => "journal_rollback_facts_changed",
            Self::OutOfRange(_) => "journal_position_out_of_range",
            Self::Database(error) => metrilark_processing::sqlx_error_class(error),
        }
    }
}

/// One `failover` session that holds the processing leader key.
#[derive(Debug)]
pub struct CursorLead {
    connection: PgConnection,
}

impl CursorLead {
    /// Takes the key on a session of its own, or refuses with
    /// [`RollbackError::WorkerRunning`].
    pub async fn take(journal: &PgPool) -> Result<Self, RollbackError> {
        let mut connection = journal.acquire().await?.detach();
        // One-line sqlx::query("…") without a trailing comma: cp_source_checks.
        let led: bool = sqlx::query("SELECT journal.processing_leader_try_failover()")
            .fetch_one(&mut connection)
            .await?
            .try_get(0)?;
        if led {
            Ok(Self { connection })
        } else {
            // The refusal is the answer; a close that fails ends with the drop.
            let _ = connection.close().await;
            Err(RollbackError::WorkerRunning)
        }
    }

    /// Check the original session only. Acquiring the key again after
    /// a disconnect would hide a window in which a worker could lead.
    pub(super) async fn ping(&mut self) -> Result<(), sqlx::Error> {
        self.connection.ping().await
    }

    /// The journal's meta, cursor and highwater, read under the key.
    pub async fn facts(&mut self) -> Result<JournalFacts, RollbackError> {
        let mut tx = self.connection.begin().await?;
        let facts = locked_facts(&mut tx).await?;
        tx.commit().await?;
        Ok(facts)
    }

    /// Writes the target in one statement, in the transaction that holds the
    /// maintenance pause; `false` when the singleton is gone. A refusal
    /// writes nothing.
    pub async fn apply(
        &mut self,
        expected: &JournalFacts,
        target: &CursorTarget,
    ) -> Result<bool, RollbackError> {
        let (txid, seq) = match target.position {
            Some(position) => (Some(position.txid.to_string()), Some(position.seq)),
            None => (None, None),
        };
        let closed_h = target.certificate.closed_h().map(|h| h.to_string());
        let mut tx = self.connection.begin().await?;
        // Preserve the maintenance pause and cursor locks from the
        // comparison through the update. A new epoch, activation, cursor
        // or watermark invalidates the plan computed outside this transaction.
        let actual = locked_facts(&mut tx).await?;
        require_unchanged(expected, &actual, target)?;
        let done = sqlx::query("UPDATE journal.journal_cursor SET dataset_id=$1, activation_id=$2, epoch=$3, txid=$4::text::xid8, seq=$5, accepted_at=$6, processed_until=$7, certificate_kind=$8, closed_h=$9::text::xid8, prefix_receipt_id=NULL, timestamp_state=$10 WHERE singleton")
            .bind(target.origin.dataset_id)
            .bind(target.origin.activation_id)
            .bind(target.epoch)
            .bind(txid)
            .bind(seq)
            .bind(target.accepted_at)
            .bind(target.processed_until)
            .bind(target.certificate.kind())
            .bind(closed_h)
            .bind(target.timestamp_state.as_str())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    /// Ends the session, which frees the key.
    pub async fn release(self) {
        let _ = self.connection.close().await;
    }
}

fn require_unchanged(
    expected: &JournalFacts,
    actual: &JournalFacts,
    target: &CursorTarget,
) -> Result<(), RollbackError> {
    if actual != expected
        || actual.origin != actual.cursor_origin
        || actual.epoch != actual.cursor_epoch
        || target.origin != actual.origin
        || target.epoch != actual.epoch
    {
        return Err(RollbackError::FactsChanged);
    }
    Ok(())
}

/// Only called within a transaction. The metadata row is locked first,
/// then the single cursor, in the same order during planning and writing.
pub(super) async fn locked_facts(
    connection: &mut PgConnection,
) -> Result<JournalFacts, RollbackError> {
    // Also check when the cursor is already at or below the target:
    // a no-op cannot certify a replay while cleanup is running.
    require_pause(connection).await?;
    require_nothing_staged(connection).await?;
    #[rustfmt::skip]
    let meta = sqlx::query("SELECT dataset_id, activation_id, epoch FROM journal.journal_meta WHERE singleton")
        .fetch_optional(&mut *connection)
        .await?
        .ok_or(RollbackError::CursorMissing)?;
    #[rustfmt::skip]
    let cursor = sqlx::query("SELECT dataset_id, activation_id, epoch, txid::text, seq, closed_h::text, processed_until FROM journal.journal_cursor WHERE singleton FOR UPDATE")
        .fetch_optional(&mut *connection)
        .await?
        .ok_or(RollbackError::CursorMissing)?;
    #[rustfmt::skip]
    let highwater = sqlx::query("SELECT txid::text, seq, closed_h::text FROM journal.processing_highwater WHERE singleton")
        .fetch_optional(connection)
        .await?
        .ok_or(RollbackError::CursorMissing)?;
    Ok(JournalFacts {
        origin: origin(&meta, 0)?,
        epoch: meta.try_get(2)?,
        cursor_origin: origin(&cursor, 0)?,
        cursor_epoch: cursor.try_get(2)?,
        cursor_position: position(&cursor, 3)?,
        cursor_closed_h: horizon(&cursor, 5)?,
        cursor_processed_until: cursor.try_get(6)?,
        highwater_position: position(&highwater, 0)?,
        highwater_closed_h: horizon(&highwater, 2)?,
    })
}

async fn require_pause(connection: &mut PgConnection) -> Result<(), RollbackError> {
    let paused: Option<bool> = sqlx::query("SELECT maint_paused_at IS NOT NULL AS paused FROM journal.journal_meta WHERE singleton FOR SHARE")
            .fetch_optional(connection)
            .await?
            .map(|row| row.try_get(0))
            .transpose()?;
    if paused != Some(true) {
        return Err(RollbackError::MaintenanceNotPaused);
    }
    Ok(())
}

/// The staged leaf keeps its fixed name from the commit that stages it to
/// the `DROP` (`cleanup_stage_event`, `cleanup_drop_staged`), whether it is
/// still attached, pending detach or detached, so its catalog row covers the
/// whole window. A stage transaction still open now would have read the pause
/// as absent, but it runs under cleanup's 5 s `transaction_timeout` and the
/// pause of step 1 is older than that: any tick that starts later sees it.
/// The catalog is readable by every login: no grant on `journal_part`.
async fn require_nothing_staged(connection: &mut PgConnection) -> Result<(), RollbackError> {
    let staged: bool = sqlx::query("SELECT EXISTS (SELECT FROM pg_catalog.pg_class AS c JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace WHERE n.nspname = 'journal_part' AND c.relname = 'event_detaching')")
            .fetch_one(connection)
            .await?
            .try_get(0)?;
    if staged {
        return Err(RollbackError::CleanupStaged);
    }
    Ok(())
}

fn origin(row: &PgRow, first: usize) -> Result<RestoreOrigin, RollbackError> {
    Ok(RestoreOrigin {
        dataset_id: row.try_get(first)?,
        activation_id: row.try_get(first + 1)?,
    })
}

/// `xid8` and its sequence travel as text and `bigint`: u64 does not fit a
/// signed column type.
fn position(row: &PgRow, first: usize) -> Result<Option<JournalPos>, RollbackError> {
    let txid: Option<String> = row.try_get(first)?;
    let seq: Option<i64> = row.try_get(first + 1)?;
    match (txid, seq) {
        (Some(txid), Some(seq)) => txid
            .parse()
            .map(|txid| Some(JournalPos::new(txid, seq)))
            .map_err(|_| RollbackError::OutOfRange("txid")),
        (None, None) => Ok(None),
        _ => Err(RollbackError::OutOfRange("position_half_null")),
    }
}

fn horizon(row: &PgRow, column: usize) -> Result<Option<u64>, RollbackError> {
    let text: Option<String> = row.try_get(column)?;
    text.map(|text| {
        text.parse()
            .map_err(|_| RollbackError::OutOfRange("closed_h"))
    })
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restore::cursor_decision::{Certificate, TimestampState};
    use uuid::Uuid;

    #[test]
    fn a_changed_generation_or_cursor_invalidates_the_write() {
        let origin = RestoreOrigin {
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
        };
        let facts = JournalFacts {
            origin,
            epoch: 1,
            cursor_origin: origin,
            cursor_epoch: 1,
            cursor_position: Some(JournalPos::new(300, 3)),
            cursor_closed_h: Some(290),
            cursor_processed_until: None,
            highwater_position: Some(JournalPos::new(500, 7)),
            highwater_closed_h: Some(490),
        };
        let target = CursorTarget {
            origin,
            epoch: 1,
            position: None,
            accepted_at: None,
            processed_until: None,
            certificate: Certificate::Bootstrap,
            timestamp_state: TimestampState::Bottom,
        };
        assert!(require_unchanged(&facts, &facts, &target).is_ok());
        let next = RestoreOrigin {
            activation_id: Uuid::from_u128(3),
            ..origin
        };
        for actual in [
            JournalFacts {
                epoch: 2,
                cursor_epoch: 2,
                ..facts.clone()
            },
            JournalFacts {
                origin: next,
                cursor_origin: next,
                ..facts.clone()
            },
            JournalFacts {
                cursor_position: Some(JournalPos::new(200, 1)),
                ..facts.clone()
            },
            JournalFacts {
                cursor_epoch: 2,
                ..facts.clone()
            },
        ] {
            assert!(matches!(
                require_unchanged(&facts, &actual, &target),
                Err(RollbackError::FactsChanged)
            ));
        }
        let wrong = CursorTarget { epoch: 2, ..target };
        assert!(matches!(
            require_unchanged(&facts, &facts, &wrong),
            Err(RollbackError::FactsChanged)
        ));
    }
}
