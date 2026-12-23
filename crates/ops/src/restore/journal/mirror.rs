//! The journal mirror of a rebased ledger cursor (3-03 handoff п. 3,
//! metering.md «Эпохи», ADR-0001 §8): the singleton takes the rebased cursor
//! and the history of the old lineage is dropped, in one transaction.
//!
//! The ordinary ledger cycle never writes this (`ledger_journal` only
//! mirrors its own commits). The input is a [`LedgerRebased`], which only the
//! committed and read-back control-plane CAS builds.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use sqlx::Row;
use sqlx::postgres::PgRow;
use thiserror::Error;

use crate::fencing::evidence::Certificate;
use crate::restore::core::allocator::Reserved;
use crate::restore::core::rebase::LedgerRebased;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum MirrorError {
    #[error("journal maintenance state was not confirmed")]
    MaintenanceUnconfirmed,
    #[error("journal singleton is missing")]
    MissingSingleton,
    /// `maint_paused_at` is NULL: the `ledger_journal` loop and cleanup may
    /// race the mirror (4-07 S12 binding). The CLI pauses first.
    #[error("journal maintenance is not paused")]
    MaintenanceNotPaused,
    #[error("journal mirror: {0}")]
    Database(#[from] sqlx::Error),
}

/// Writes the rebased cursor into `journal.ledger_position` and clears
/// `journal.ledger_position_history`. A retry writes the same row again.
pub(crate) async fn apply_restored_mirror(
    journal: &PgPool,
    rebased: &LedgerRebased,
    at: DateTime<Utc>,
) -> Result<(), MirrorError> {
    let mut tx = journal.begin().await?;
    write_mirror(&mut tx, rebased, at).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn write_mirror(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    rebased: &LedgerRebased,
    at: DateTime<Utc>,
) -> Result<(), MirrorError> {
    let origin = rebased.origin();
    let (txid, seq) = match rebased.position() {
        Some(position) => (Some(position.txid.to_string()), Some(position.seq)),
        None => (None, None),
    };
    // The pause row is share-locked until COMMIT: nobody lifts it mid-mirror.
    require_paused(paused_row(tx).await?)?;
    // One-line sqlx::query("…") without a trailing comma: cp_source_checks.
    let updated = sqlx::query("UPDATE journal.ledger_position SET dataset_id=$1, activation_id=$2, epoch=$3, txid=$4::xid8, seq=$5, at=$6 WHERE singleton")
        .bind(origin.dataset_id)
        .bind(origin.activation_id)
        .bind(rebased.epoch())
        .bind(txid)
        .bind(seq)
        .bind(at)
        .execute(&mut **tx)
        .await?;
    if updated.rows_affected() != 1 {
        return Err(MirrorError::MissingSingleton);
    }
    sqlx::query("DELETE FROM journal.ledger_position_history")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Check both the current reservation and the immutable receipt row
/// written by reserve_generation, with maintenance paused throughout.
pub(crate) async fn pending_lineage(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    child: &Reserved,
    parent: Uuid,
    proof: &Certificate,
) -> Result<bool, MirrorError> {
    require_paused(paused_row(tx).await?)?;
    let (Ok(bytes), Ok(rows)) = (
        i64::try_from(proof.coverage_bytes),
        i64::try_from(proof.coverage_rows),
    ) else {
        return Ok(false);
    };
    #[rustfmt::skip]
    let row = sqlx::query("SELECT EXISTS (SELECT 1 FROM journal.journal_meta m JOIN journal.generation_lineage g ON g.dataset_id=m.dataset_id AND g.child_generation=m.generation AND g.child_activation_id=m.activation_id AND g.operation_id=m.operation_id AND g.target_slot=m.active_slot AND g.target_incarnation=m.incarnation WHERE m.singleton AND m.phase='pending' AND m.dataset_id=$1 AND m.activation_id=$2 AND m.generation=$3 AND m.operation_id=$4 AND g.parent_activation_id=$5 AND g.receipt_id=$6 AND g.receipt_sha256=$7 AND g.coverage_id=$8 AND g.coverage_sha256=$9 AND g.coverage_bytes=$10 AND g.coverage_rows=$11 AND g.certificate_kind='monotone_processed' AND g.closed_h::text=$12 AND g.surviving_txid::text=$13 AND g.surviving_seq=$14)")
        .bind(child.dataset).bind(child.activation).bind(child.generation).bind(child.operation)
        .bind(parent).bind(proof.receipt_id).bind(&proof.receipt_sha256[..])
        .bind(proof.coverage_id).bind(&proof.coverage_sha256[..]).bind(bytes).bind(rows)
        .bind(&proof.closed_h).bind(&proof.surviving_txid).bind(proof.surviving_seq)
        .fetch_one(&mut **tx).await?;
    Ok(row.try_get(0)?)
}

pub(crate) async fn mirror_matches(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    rebased: &LedgerRebased,
) -> Result<bool, MirrorError> {
    let pos = rebased.position();
    #[rustfmt::skip]
    let row = sqlx::query("SELECT EXISTS (SELECT 1 FROM journal.ledger_position WHERE singleton AND dataset_id=$1 AND activation_id=$2 AND epoch=$3 AND txid::text IS NOT DISTINCT FROM $4 AND seq IS NOT DISTINCT FROM $5) AND NOT EXISTS (SELECT 1 FROM journal.ledger_position_history)")
        .bind(rebased.origin().dataset_id).bind(rebased.origin().activation_id).bind(rebased.epoch())
        .bind(pos.map(|p| p.txid.to_string())).bind(pos.map(|p| p.seq))
        .fetch_one(&mut **tx).await?;
    Ok(row.try_get(0)?)
}

/// Refuses unless journal maintenance is paused; checked before the control
/// plane is rebased, so a missing pause costs no CAS.
pub(crate) async fn maintenance_paused(journal: &PgPool) -> Result<(), MirrorError> {
    let mut tx = journal.begin().await?;
    let pause = paused_row(&mut tx).await?;
    tx.commit().await?;
    require_paused(pause)
}

/// The pause flag, share-locked until the caller's COMMIT.
async fn paused_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Option<PgRow>, MirrorError> {
    let row = sqlx::query("SELECT maint_paused_at IS NOT NULL AS paused FROM journal.journal_meta WHERE singleton FOR SHARE")
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row)
}

fn require_paused(row: Option<PgRow>) -> Result<(), MirrorError> {
    let paused: Option<bool> = row.map(|row| row.try_get(0)).transpose()?;
    match paused {
        Some(true) => Ok(()),
        _ => Err(MirrorError::MaintenanceNotPaused),
    }
}

/// Readback on a repeat of step 16. A missing singleton is not a
/// confirmation and a new manual pause must not be changed.
pub async fn maintenance_resumed(journal: &PgPool) -> Result<bool, MirrorError> {
    let mut tx = journal.begin().await?;
    let row = paused_row(&mut tx)
        .await?
        .ok_or(MirrorError::MissingSingleton)?;
    let paused: bool = row.try_get(0)?;
    tx.commit().await?;
    Ok(!paused)
}

/// Restore step 1 (decision 0-22): journal cleanup stops at its next check.
/// `true` when this call paused; a repeat keeps the first moment and reason.
pub async fn pause_maintenance(journal: &PgPool, reason: &str) -> Result<bool, MirrorError> {
    change_maintenance(journal, Some(reason)).await
}

/// Restore step 16: the pause goes, under an audited command only.
pub async fn resume_maintenance(journal: &PgPool) -> Result<bool, MirrorError> {
    change_maintenance(journal, None).await
}

// An UPDATE affecting zero rows is a retry only if the singleton still
// exists in the requested state. Confirm under the same transaction.
async fn change_maintenance(journal: &PgPool, reason: Option<&str>) -> Result<bool, MirrorError> {
    let mut tx = journal.begin().await?;
    let changed = match reason {
        Some(reason)=>sqlx::query("UPDATE journal.journal_meta SET maint_paused_at = now(), maint_pause_reason = $1 WHERE singleton AND maint_paused_at IS NULL")
            .bind(reason).execute(&mut *tx).await?,
        None=>sqlx::query("UPDATE journal.journal_meta SET maint_paused_at = NULL, maint_pause_reason = NULL WHERE singleton AND maint_paused_at IS NOT NULL")
            .execute(&mut *tx).await?,
    };
    let paused: bool = paused_row(&mut tx)
        .await?
        .ok_or(MirrorError::MissingSingleton)?
        .try_get(0)?;
    if paused != reason.is_some() {
        return Err(MirrorError::MaintenanceUnconfirmed);
    }
    tx.commit().await?;
    Ok(changed.rows_affected() == 1)
}
