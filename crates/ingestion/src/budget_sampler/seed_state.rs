//! Read the global marker in the caller's snapshot, rejecting seed fields elsewhere.
use super::types::{Cursor, Position, SeedState};
use sqlx::PgConnection;
use sqlx::Row as _;

pub(crate) async fn read(connection: &mut PgConnection) -> Result<SeedState, sqlx::Error> {
    let rows = sqlx::query("SELECT b.scope, b.seeded_epoch, b.seed_op_id, b.seed_phase, b.seed_target_dataset_id, b.seed_target_activation_id, b.seed_target_epoch, b.seed_old_source_sha256, b.seed_input_sha256, b.seed_cut_dataset_id, b.seed_cut_activation_id, b.seed_cut_epoch, b.seed_cut_txid::text, b.seed_cut_seq, b.ledger_final_receipt_id FROM journal.budget_snapshot b WHERE b.seeded_epoch IS NOT NULL OR b.seed_op_id IS NOT NULL OR b.seed_phase IS NOT NULL OR b.seed_target_dataset_id IS NOT NULL OR b.seed_target_activation_id IS NOT NULL OR b.seed_target_epoch IS NOT NULL OR b.seed_old_source_sha256 IS NOT NULL OR b.seed_input_sha256 IS NOT NULL OR b.seed_cut_dataset_id IS NOT NULL OR b.seed_cut_activation_id IS NOT NULL OR b.seed_cut_epoch IS NOT NULL OR b.seed_cut_txid IS NOT NULL OR b.seed_cut_seq IS NOT NULL OR b.ledger_final_receipt_id IS NOT NULL")
        .fetch_all(&mut *connection).await?;
    let [row] = rows.as_slice() else {
        return Ok(if rows.is_empty() {
            SeedState::Absent
        } else {
            SeedState::Malformed
        });
    };
    if row.try_get::<&str, _>(0)? != "global" {
        return Ok(SeedState::Malformed);
    }
    let epoch: Option<i32> = row.try_get(1)?;
    let op: Option<uuid::Uuid> = row.try_get(2)?;
    let phase: Option<&str> = row.try_get(3)?;
    let target_columns = (row.try_get(4)?, row.try_get(5)?, row.try_get(6)?);
    let target = super::sql::origin_from(target_columns.0, target_columns.1, target_columns.2);
    if target.is_none() && target_columns != (None, None, None) {
        return Ok(SeedState::Malformed);
    }
    let old: Option<Vec<u8>> = row.try_get(7)?;
    let input: Option<Vec<u8>> = row.try_get(8)?;
    let cut_columns = (row.try_get(9)?, row.try_get(10)?, row.try_get(11)?);
    let cut_origin = super::sql::origin_from(cut_columns.0, cut_columns.1, cut_columns.2);
    if cut_origin.is_none() && cut_columns != (None, None, None) {
        return Ok(SeedState::Malformed);
    }
    let txid: Option<String> = row.try_get(12)?;
    let seq: Option<i64> = row.try_get(13)?;
    let receipt: Option<uuid::Uuid> = row.try_get(14)?;
    if op.is_none()
        && phase.is_none()
        && target.is_none()
        && old.is_none()
        && input.is_none()
        && cut_origin.is_none()
        && txid.is_none()
        && seq.is_none()
        && receipt.is_none()
    {
        // seeded_epoch alone is no state: genesis has no seed field at all.
        return Ok(SeedState::Malformed);
    }
    let Some(target) = target else {
        return Ok(SeedState::Malformed);
    };
    if op.is_none() || old.as_ref().is_none_or(|hash| hash.len() != 32) {
        return Ok(SeedState::Malformed);
    }
    if phase == Some("held_old_source")
        && input.is_none()
        && cut_origin.is_none()
        && txid.is_none()
        && seq.is_none()
        && receipt.is_none()
    {
        return Ok(SeedState::Held { target });
    }
    let (Some(origin), Ok(position)) = (cut_origin, Position::from_columns(txid.as_deref(), seq))
    else {
        return Ok(SeedState::Malformed);
    };
    if input.as_ref().is_none_or(|hash| hash.len() != 32) || receipt.is_none() || origin != target {
        return Ok(SeedState::Malformed);
    }
    Ok(match phase {
        Some("final_staged") => SeedState::Staged { target },
        Some("verified") if epoch == Some(target.epoch) => SeedState::Verified {
            target,
            cut: Cursor { origin, position },
            seeded_epoch: target.epoch,
        },
        _ => SeedState::Malformed,
    })
}
