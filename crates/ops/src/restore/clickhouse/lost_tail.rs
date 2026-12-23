//! Step 5: lost-tail cleanup, only by ADR-0001 §4а.
//!
//! Raw at or below C is kept even when the journal no longer holds its row
//! (retention 72 h / 8 GiB). Raw of the parent above C that is absent from
//! the complete post-promotion S is deleted only with every proof at once:
//! the verified cut (complete S, captured after promotion, before
//! admission), a frozen replayed monotone highwater H = C, a verified
//! dataset/activation origin of the copy, and the no-pruning proof (WAL/CAS,
//! §9, full-partition coverage). Never by a missing `journal_seq`, MAX or a
//! first new row alone. Without the proofs the restore is INCOMPLETE and raw
//! stays as it is.
use super::ChRestoreError;
use clickhouse::Client;
use metrilark_metering::restore_position::{RawFate, VerifiedCut, raw_fate};
use metrilark_processing::JournalPos;

const POSITIONS: &str = include_str!("lost_tail_positions.ch.sql");
const DELETE: &str = include_str!("lost_tail_delete.ch.sql");

/// The tables whose rows carry a journal position of one event.
pub const TAIL_TABLES: [&str; 3] = ["events_raw", "events_raw_staging", "quarantine"];

/// One epoch's band of `journal.event_seq` (`R(e)`, `install_generation_bounds`).
const SEQ_WIDTH: i64 = 1 << 40;

pub fn epoch_seq_band(epoch: u32) -> (i64, i64) {
    let epoch = i64::from(epoch);
    ((epoch - 1) * SEQ_WIDTH + 1, epoch * SEQ_WIDTH)
}

/// The proofs ADR-0001 §4а needs besides the verified cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailProof {
    /// The frozen, replayed, monotone processing highwater.
    pub highwater: JournalPos,
    /// The copy's rows are the exact parent dataset/activation.
    pub origin_verified: bool,
    /// WAL/CAS, §9 and full-partition coverage: S was not pruned.
    pub no_pruning: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailPlan {
    /// Every observed row is at or below C or an exact member of S.
    Nothing,
    Delete(Vec<JournalPos>),
}

pub fn plan_lost_tail(
    cut: &VerifiedCut,
    proof: &TailProof,
    observed: &[JournalPos],
) -> Result<TailPlan, ChRestoreError> {
    let lost: Vec<JournalPos> = observed
        .iter()
        .copied()
        .filter(|position| raw_fate(cut, *position) == RawFate::LostTail)
        .collect();
    if lost.is_empty() {
        return Ok(TailPlan::Nothing);
    }
    if proof.highwater != cut.cut().certified {
        return Err(ChRestoreError::LostTailUnproven("highwater is not C"));
    }
    if !proof.origin_verified {
        return Err(ChRestoreError::LostTailUnproven("copy origin not verified"));
    }
    if !proof.no_pruning {
        return Err(ChRestoreError::LostTailUnproven(
            "suffix pruning not excluded",
        ));
    }
    Ok(TailPlan::Delete(lost))
}

#[derive(clickhouse::Row, serde::Deserialize)]
struct Position {
    txid: u64,
    seq: i64,
}

/// Parent-epoch rows of `table` above C.
pub async fn positions_above(
    client: &Client,
    table: &str,
    parent_epoch: u32,
    certified: JournalPos,
) -> Result<Vec<JournalPos>, ChRestoreError> {
    let (seq_from, seq_to) = epoch_seq_band(parent_epoch);
    let rows = client
        .query(POSITIONS)
        .param("table", table)
        .param("seq_from", seq_from)
        .param("seq_to", seq_to)
        .param("certified_txid", certified.txid)
        .param("certified_seq", certified.seq)
        .fetch_all::<Position>()
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| JournalPos::new(row.txid, row.seq))
        .collect())
}

/// Scans every tail table, plans, and deletes the lost tail synchronously
/// (`mutations_sync = 2`). Returns the number of positions removed.
pub async fn clean_lost_tail(
    client: &Client,
    cut: &VerifiedCut,
    proof: &TailProof,
    parent_epoch: u32,
) -> Result<usize, ChRestoreError> {
    let certified = cut.cut().certified;
    let mut removed = 0;
    for table in TAIL_TABLES {
        let observed = positions_above(client, table, parent_epoch, certified).await?;
        let TailPlan::Delete(lost) = plan_lost_tail(cut, proof, &observed)? else {
            continue;
        };
        let (seq_from, seq_to) = epoch_seq_band(parent_epoch);
        client
            .clone()
            .with_setting("mutations_sync", "2")
            .query(DELETE)
            .param("table", table)
            .param("seq_from", seq_from)
            .param("seq_to", seq_to)
            .param("seqs", lost.iter().map(|p| p.seq).collect::<Vec<_>>())
            .execute()
            .await?;
        removed += lost.len();
    }
    Ok(removed)
}

#[cfg(test)]
#[path = "lost_tail_tests.rs"]
mod tests;
