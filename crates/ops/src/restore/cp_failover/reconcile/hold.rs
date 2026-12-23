//! `registry_hold` rebuilt from the copy at every reconcile (data model
//! §registry_hold, решение 0-27): a PITR that rolled the table back loses
//! nothing, a confirmed entry the registry no longer holds is held again, and
//! a verified void lifts its hold. One transaction for the whole rebuild.
use super::ReconcileError;
use super::confirm::Decision;
use super::read::CopyEntry;
use sqlx::PgPool;

/// What the rebuild changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HoldChanges {
    /// Entries held after this reconcile (new or kept).
    pub held: u64,
    /// Holds this reconcile lifted with a void.
    pub voided: u64,
}

/// Writes the hold of every `Hold` and `Void` decision.
pub async fn rebuild(
    pool: &PgPool,
    decisions: &[(&CopyEntry, Decision)],
) -> Result<HoldChanges, ReconcileError> {
    let mut tx = pool.begin().await?;
    let mut changes = HoldChanges::default();
    for (copy, decision) in decisions {
        let seq = copy.entry.registry_seq;
        match decision {
            Decision::Hold => {
                hold(&mut tx, copy).await?;
                changes.held += 1;
            }
            Decision::Void => changes.voided += void(&mut tx, seq).await?,
            Decision::Present | Decision::Apply => {}
        }
    }
    tx.commit().await?;
    Ok(changes)
}

async fn hold(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    copy: &CopyEntry,
) -> Result<(), ReconcileError> {
    let entry = &copy.entry;
    sqlx::query!(
        "/*cp:reconcile_hold_insert*/ INSERT INTO public.registry_hold (registry_seq,kind,organization_id,project_id,user_id,up_to_generation,key_name) VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (registry_seq) DO NOTHING",
        entry.registry_seq,
        entry.kind,
        entry.organization_id,
        entry.project_id,
        entry.user_id,
        entry.up_to_generation,
        entry.key_name,
    )
    .execute(&mut **tx)
    .await?;
    // Confirmed, yet the registry lacks it: the confirmation rolled back.
    sqlx::query!(
        "/*cp:reconcile_hold_reopen*/ UPDATE public.registry_hold SET confirmed_at=NULL WHERE registry_seq=$1 AND confirmed_at IS NOT NULL",
        entry.registry_seq,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn void(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    seq: i64,
) -> Result<u64, ReconcileError> {
    let voided = sqlx::query!(
        "/*cp:reconcile_hold_void*/ UPDATE public.registry_hold SET voided_at=now() WHERE registry_seq=$1 AND voided_at IS NULL AND confirmed_at IS NULL",
        seq,
    )
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(voided)
}

/// R-16: a held or voided number is never handed to a new fence, so a later
/// `--confirm` cannot collide (23505). Only raises the sequence.
pub async fn seq_floor(pool: &PgPool, floor: i64) -> Result<(), ReconcileError> {
    sqlx::query!(
        "/*cp:reconcile_registry_seq_floor*/ SELECT public.deletion_registry_seq_floor($1) AS registry_seq",
        floor,
    )
    .fetch_one(pool)
    .await?;
    Ok(())
}

/// Marks the hold of an entry `--confirm` (or the promote rule) applied.
pub async fn confirm(pool: &PgPool, seq: i64) -> Result<(), ReconcileError> {
    sqlx::query!(
        "/*cp:reconcile_hold_confirm*/ UPDATE public.registry_hold SET confirmed_at=now() WHERE registry_seq=$1 AND confirmed_at IS NULL AND voided_at IS NULL",
        seq,
    )
    .execute(pool)
    .await?;
    Ok(())
}
