//! Step 9, R7. Read the protected parent and all retained positions after
//! it on the frozen source, before reserve. The caller quiesces writers
//! and DDL and authenticates the ancestry receipts. This is observation,
//! not permission to correct: the caller must still run R7 adjudication.

use super::cursors::JournalReadError;
use crate::restore::core::{
    adjudication::{ExposureState, ParentHighwater, Position, RecoverySuffix},
    valid_position,
};
use chrono::{DateTime, Utc};
use metrilark_ingestion::budget_sampler::seed;
use metrilark_metering::OriginIdentity;
use sqlx::PgConnection;
use sqlx::PgPool;
use sqlx::Row;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExposureSnapshot {
    pub highwater: ParentHighwater,
    pub suffix: RecoverySuffix,
    /// First surviving position in journal order, including the covered prefix.
    pub oldest: Option<seed::Position>,
    /// UTC hour of that position, not the earliest timestamp in the suffix.
    pub h0_hour: Option<DateTime<Utc>>,
    pub h0_positions: Option<[u8; 32]>,
    /// The protected cut survives even if retention removed the whole prefix.
    pub frozen_cut: seed::Cursor,
}

impl ExposureSnapshot {
    /// Match the exact source cut, including explicit bottom. The target
    /// generation of a subsequent reserve need not be the source generation.
    pub fn check_operation(&self, operation: &seed::Operation) -> Result<(), JournalReadError> {
        operation
            .validate()
            .map_err(|_| JournalReadError("exposure_operation_invalid"))?;
        if operation.source.frozen_cut != self.frozen_cut {
            return Err(JournalReadError("exposure_cut_changed"));
        }
        Ok(())
    }
}

/// The maintenance pause and local login are checked in the same snapshot
/// as H. A foreign or unsupported parent is never silently relabelled.
pub async fn snapshot(
    journal: &PgPool,
    expected: seed::Origin,
) -> Result<ExposureSnapshot, JournalReadError> {
    expected
        .validate()
        .map_err(|_| JournalReadError("exposure_origin_invalid"))?;
    let mut tx = readonly(journal).await?;
    let result = read_in(&mut tx, expected).await?;
    tx.commit().await?;
    Ok(result)
}

pub(super) async fn readonly(
    journal: &PgPool,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, JournalReadError> {
    let mut tx = journal.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

pub(super) async fn read_in(
    db: &mut PgConnection,
    expected: seed::Origin,
) -> Result<ExposureSnapshot, JournalReadError> {
    let highwater = parent(db, expected).await?;
    let first = first_retained(db, expected.epoch).await?;
    let suffix = scan(db, &highwater).await?;
    let mut result = finish(highwater, first, suffix)?;
    if let Some((oldest, hour)) = first {
        result.h0_positions = Some(first_hour_positions(db, hour, oldest, expected.epoch).await?);
    }
    Ok(result)
}

async fn parent(
    db: &mut PgConnection,
    expected: seed::Origin,
) -> Result<ParentHighwater, JournalReadError> {
    // Same branch only. An inherited highwater needs a separate ancestry
    // proof, even when its numeric position matches. Pending detach can
    // hide a leaf from a scan of the partitioned parent.
    #[rustfmt::skip]
    let row = sqlx::query("SELECT m.dataset_id, m.activation_id, m.epoch, h.txid::text, h.seq, h.closed_h::text, h.exposure_state, h.qualified_floor_p, h.exposure_continuity_id, h.exposure_continuity_sha256 FROM journal.journal_meta m CROSS JOIN journal.processing_highwater h WHERE m.singleton AND h.singleton AND session_user='failover' AND current_user='failover' AND pg_catalog.current_setting('row_security')='off' AND NOT pg_catalog.pg_is_in_recovery() AND m.phase='active' AND m.maint_paused_at IS NOT NULL AND m.generation=m.epoch AND (h.dataset_id,h.origin_activation_id,h.epoch)=(m.dataset_id,m.activation_id,m.epoch) AND h.ancestry_receipt_id IS NULL AND (h.exposure_dataset_id,h.exposure_activation_id,h.exposure_epoch)=(h.dataset_id,h.origin_activation_id,h.epoch) AND (h.exposure_txid,h.exposure_seq) IS NOT DISTINCT FROM (h.txid,h.seq) AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_inherits WHERE inhparent='journal.event'::regclass AND inhdetachpending)")
        .fetch_optional(db)
        .await?
        .ok_or(JournalReadError("exposure_highwater_unavailable"))?;
    let actual = seed::Origin {
        dataset_id: row.try_get(0)?,
        activation_id: row.try_get(1)?,
        epoch: row.try_get(2)?,
    };
    if actual != expected {
        return Err(JournalReadError("exposure_origin_mismatch"));
    }
    let covered_cut = position(row.try_get(3)?, row.try_get(4)?, actual.epoch)?;
    let horizon = row
        .try_get::<Option<String>, _>(5)?
        .map(|value| {
            value
                .parse::<u64>()
                .map_err(|_| JournalReadError("exposure_horizon_invalid"))
        })
        .transpose()?;
    if horizon == Some(0) || covered_cut.is_some_and(|cut| horizon.is_none_or(|h| cut.txid >= h)) {
        return Err(JournalReadError("exposure_horizon_invalid"));
    }
    let continuity_id: Option<Uuid> = row.try_get(8)?;
    let digest: Option<Vec<u8>> = row.try_get(9)?;
    if continuity_id.is_none_or(|id| id.is_nil())
        || digest.is_none_or(|bytes| bytes.len() != 32 || bytes.iter().all(|b| *b == 0))
    {
        return Err(JournalReadError("exposure_continuity_missing"));
    }
    Ok(ParentHighwater {
        origin: OriginIdentity {
            dataset_id: actual.dataset_id,
            activation_id: actual.activation_id,
            epoch: actual.epoch,
        },
        covered_cut,
        state: ExposureState::parse(row.try_get(6)?),
        qualified_floor_p: row.try_get(7)?,
        continuity_id,
    })
}

async fn first_retained(
    db: &mut PgConnection,
    epoch: i32,
) -> Result<Option<(Position, DateTime<Utc>)>, JournalReadError> {
    #[rustfmt::skip]
    let rows = sqlx::query("SELECT txid::text, seq, pg_catalog.date_trunc('hour', accepted_at, 'UTC') FROM journal.event ORDER BY journal.event.txid, seq LIMIT 2")
        .fetch_all(db)
        .await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let invalid = JournalReadError("exposure_first_invalid");
    let first = position(row.try_get(0)?, row.try_get(1)?, epoch)?.ok_or(invalid)?;
    if let Some(next) = rows.get(1)
        && position(next.try_get(0)?, next.try_get(1)?, epoch)? <= Some(first)
    {
        return Err(JournalReadError("exposure_order_invalid"));
    }
    Ok(Some((first, row.try_get(2)?)))
}

// Keyset pages include one lookahead so a duplicate straddling a
// page boundary is rejected before the next strict lower bound.
async fn first_hour_positions(
    db: &mut PgConnection,
    hour: DateTime<Utc>,
    first: Position,
    epoch: i32,
) -> Result<[u8; 32], JournalReadError> {
    let mut positions = seed::sink_actor::gap::PositionDigest::default();
    let mut lower = None::<Position>;
    let end = hour
        .checked_add_signed(chrono::Duration::hours(1))
        .ok_or(JournalReadError("exposure_hour"))?;
    loop {
        #[rustfmt::skip]
        let rows=sqlx::query("SELECT e.txid::text,e.seq FROM journal.event e WHERE e.accepted_at>=$1 AND e.accepted_at<$2 AND ($3::text IS NULL OR (e.txid,e.seq)>($3::text::xid8,$4::bigint)) ORDER BY e.txid,e.seq LIMIT 4097")
            .bind(hour).bind(end).bind(lower.map(|p|p.txid.to_string())).bind(lower.map(|p|p.seq)).fetch_all(&mut *db).await?;
        if rows.is_empty() {
            return Err(JournalReadError("exposure_hour_missing"));
        }
        for (index, row) in rows.iter().enumerate() {
            let p = position(row.try_get(0)?, row.try_get(1)?, epoch)?
                .ok_or(JournalReadError("exposure_position_invalid"))?;
            if lower.map_or(p != first, |previous| p <= previous) {
                return Err(JournalReadError("exposure_order_invalid"));
            }
            if index < 4096 {
                positions.push(wire(p));
                lower = Some(p);
            }
        }
        if rows.len() <= 4096 {
            break;
        }
    }
    Ok(positions.finish())
}

// Exactly the strict positional suffix across all hours. The descending
// predecessor identifies the last tuple without taking independent maxima
// of txid and seq. Duplicate tuples and malformed interior rows invalidate
// the whole scan. Only the aggregate crosses the database connection.
async fn scan(
    db: &mut PgConnection,
    highwater: &ParentHighwater,
) -> Result<RecoverySuffix, JournalReadError> {
    let after = highwater.covered_cut;
    let epoch = highwater.origin.epoch;
    #[rustfmt::skip]
    let row = sqlx::query("SELECT count(*), min(accepted_at), max(txid::text) FILTER (WHERE prev_txid IS NULL), max(seq) FILTER (WHERE prev_txid IS NULL), coalesce(bool_and(isfinite(accepted_at) AND txid>'0'::xid8 AND txid<='9223372036854775807'::xid8 AND seq BETWEEN 1 AND $3 AND (prev_txid IS NULL OR (txid,seq)<(prev_txid,prev_seq))),true) FROM (SELECT txid, seq, accepted_at, lag(txid) OVER w AS prev_txid, lag(seq) OVER w AS prev_seq FROM journal.event WHERE $1::text IS NULL OR (txid,seq)>($1::text::xid8,$2::bigint) WINDOW w AS (ORDER BY txid DESC, seq DESC)) AS suffix")
        .bind(after.map(|p| p.txid.to_string()))
        .bind(after.map(|p| p.seq))
        .bind(i64::from(epoch) * (1_i64 << 40))
        .fetch_one(db)
        .await?;
    if !row.try_get::<bool, _>(4)? {
        return Err(JournalReadError("exposure_order_invalid"));
    }
    Ok(RecoverySuffix {
        origin: highwater.origin.clone(),
        after,
        count: u64::try_from(row.try_get::<i64, _>(0)?)
            .map_err(|_| JournalReadError("exposure_count_invalid"))?,
        min_accepted_at: row.try_get(1)?,
        cut: position(row.try_get(2)?, row.try_get(3)?, epoch)?,
        all_hours: true,
    })
}

fn position(
    txid: Option<String>,
    seq: Option<i64>,
    epoch: i32,
) -> Result<Option<Position>, JournalReadError> {
    let invalid = || JournalReadError("exposure_position_invalid");
    let (txid, seq) = match (txid, seq) {
        (None, None) => return Ok(None),
        (Some(txid), Some(seq)) => (txid.parse().map_err(|_| invalid())?, seq),
        _ => return Err(invalid()),
    };
    let position = Position { txid, seq };
    if !valid_position(position, epoch) {
        return Err(invalid());
    }
    Ok(Some(position))
}

fn wire(p: Position) -> seed::Position {
    seed::Position {
        txid: p.txid,
        seq: p.seq,
    }
}

fn finish(
    highwater: ParentHighwater,
    first: Option<(Position, DateTime<Utc>)>,
    suffix: RecoverySuffix,
) -> Result<ExposureSnapshot, JournalReadError> {
    let oldest = first.map(|(position, _)| position);
    let empty = suffix.count == 0;
    if empty != suffix.min_accepted_at.is_none()
        || empty != suffix.cut.is_none()
        || suffix
            .cut
            .is_some_and(|cut| Some(cut) <= highwater.covered_cut || oldest.is_none_or(|p| p > cut))
        || (empty && oldest > highwater.covered_cut)
    {
        return Err(JournalReadError("exposure_suffix_invalid"));
    }
    let origin = &highwater.origin;
    let frozen_cut = seed::Cursor {
        origin: seed::Origin {
            dataset_id: origin.dataset_id,
            activation_id: origin.activation_id,
            epoch: origin.epoch,
        },
        position: suffix.cut.or(highwater.covered_cut).map(wire),
    };
    Ok(ExposureSnapshot {
        oldest: oldest.map(wire),
        h0_hour: first.map(|(_, hour)| hour),
        h0_positions: None,
        highwater,
        suffix,
        frozen_cut,
    })
}

#[cfg(test)]
#[path = "exposure_tests.rs"]
mod tests;
