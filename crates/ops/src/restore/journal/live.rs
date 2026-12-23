//! Check the unchanged first generation only after mirror normalization.
//! Keep the pause and mirror share-locked during the protected exchange.
//! The caller must still quiesce producers, maintenance and partition DDL.
use super::{
    cursors::JournalReadError,
    exposure::{self, ExposureSnapshot},
    rollback::CursorLead,
};
use crate::restore::core::{
    adjudication::Position,
    cut_file::{self, Partition, Readback},
    cut_rows::{Rows, Summary},
};
use chrono::{DateTime, Utc};
use metrilark_ingestion::budget_sampler::seed::Cursor;
use metrilark_metering::restore_position::{FrozenCutView, JournalPos};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::Connection;
use sqlx::PgPool;
use sqlx::Row;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

const REFUSED: JournalReadError = JournalReadError("live_journal_unconfirmed");

/// Part of the source commitment. The volume is independent of the SSH
/// installation identifier. No pause reason or connection details leave PG.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Witness {
    pub(crate) identity: super::coverage::Identity,
    cursor: Cursor,
    exposure_sha256: [u8; 32],
    pub volume: Uuid,
    paused_at: DateTime<Utc>,
    pub candidate: Option<(Uuid, Uuid)>,
    pub(crate) mirrored_at: DateTime<Utc>,
    // Compared on fresh reads. The original source format predates replay.
    #[serde(skip)]
    history: Vec<DateTime<Utc>>,
    pub(super) closed_h: String,
    continuity: [u8; 32],
    suffix_positions: [u8; 32],
    pub(super) suffix_times: Summary,
    pub(super) partitions: Vec<Partition>,
}

fn start(certified: JournalPos) -> Sha256 {
    Sha256::new()
        .chain_update(b"metrilark-live-positions-v1\0")
        .chain_update(certified.txid.to_be_bytes())
        .chain_update(certified.seq.to_be_bytes())
}

fn append(hash: &mut Sha256, position: JournalPos) {
    hash.update(position.txid.to_be_bytes());
    hash.update(position.seq.to_be_bytes());
}

impl Witness {
    /// Reconstruct only the two mirror fields advanced by the worker.
    /// The caller checks this entire image against the original digest.
    pub(crate) fn original(
        &self,
        cursor: Cursor,
        at: DateTime<Utc>,
    ) -> Result<Self, JournalReadError> {
        if self.history.is_empty() || self.cursor.origin != cursor.origin || self.mirrored_at <= at
        {
            return Err(REFUSED);
        }
        Ok(Self {
            cursor,
            mirrored_at: at,
            ..self.clone()
        })
    }

    pub(crate) fn source_digest(&self) -> Result<[u8; 32], JournalReadError> {
        Ok(Sha256::new()
            .chain_update(b"metrilark-live-source-v1\0")
            .chain_update(serde_json::to_vec(self).map_err(|_| REFUSED)?)
            .finalize()
            .into())
    }

    pub fn matches_body(&self, proof: &Readback<'_>, cut: &FrozenCutView, operation: Uuid) -> bool {
        let header = proof.header;
        header.operation == operation
            && header.system_identifier == self.identity.system
            && header.timeline == self.identity.timeline
            && self.source_digest().ok() == Some(header.source_sha256)
            && header.dataset == cut.parent.dataset_id
            && header.activation == cut.parent.activation_id
            && header.volume == self.volume
            && header.certified.txid == cut.certified.txid
            && header.certified.seq == cut.certified.seq
            && header.closed_h.to_string() == self.closed_h
            && header.partitions == self.partitions
            && proof.manifest.suffix == self.suffix_times
            && self.matches_cut(cut)
    }

    fn matches_cut(&self, cut: &FrozenCutView) -> bool {
        let mut hash = start(cut.certified);
        for &position in &cut.suffix {
            append(&mut hash, position);
        }
        self.suffix_positions == <[u8; 32]>::from(hash.finalize())
    }
}

// Never filter away an invalid child. A default, detaching or nested
// partition, or the sentinel beyond the inventory limit, closes the cut.
pub(super) async fn partitions(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Vec<Partition>, JournalReadError> {
    let rows = sqlx::query("SELECT c.oid::bigint, b.lo, NOT h.inhdetachpending AND n.nspname='journal' AND c.relkind='r' AND c.relpersistence='p' AND c.relispartition AND pg_catalog.pg_get_expr(c.relpartbound,c.oid)=pg_catalog.format('FOR VALUES FROM (%L) TO (%L)',b.lo,b.lo + interval '1 hour') FROM pg_catalog.pg_inherits h JOIN pg_catalog.pg_class c ON c.oid=h.inhrelid JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace CROSS JOIN LATERAL (SELECT pg_catalog.substring(pg_catalog.pg_get_expr(c.relpartbound,c.oid), '^FOR VALUES FROM [(]''([^'']+)''[)] TO [(]''[^'']+''[)]$')::timestamptz AS lo) b WHERE h.inhparent='journal.event'::regclass ORDER BY b.lo, c.oid LIMIT 4097")
        .fetch_all(&mut **tx).await?;
    let mut parts = Vec::with_capacity(rows.len());
    for row in rows {
        if row.try_get::<Option<bool>, _>(2)? != Some(true) {
            return Err(REFUSED);
        }
        let lower: DateTime<Utc> = row.try_get(1)?;
        parts.push(Partition {
            oid: u32::try_from(row.try_get::<i64, _>(0)?).map_err(|_| REFUSED)?,
            lower,
            upper: lower
                .checked_add_signed(chrono::Duration::hours(1))
                .ok_or(REFUSED)?,
        });
    }
    if !cut_file::inventory(&parts) {
        return Err(REFUSED);
    }
    Ok(parts)
}

pub(super) async fn page(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    last: JournalPos,
) -> Result<Vec<(Position, DateTime<Utc>)>, JournalReadError> {
    let rows = sqlx::query("SELECT e.txid::text, e.seq, e.accepted_at FROM journal.event e WHERE (e.txid,e.seq)>($1::text::xid8,$2::bigint) ORDER BY e.txid,e.seq LIMIT 2048")
        .bind(last.txid.to_string()).bind(last.seq).fetch_all(&mut **tx).await?;
    if rows.is_empty() {
        return Err(REFUSED);
    }
    rows.into_iter()
        .map(|row| {
            let txid = row.try_get::<String, _>(0)?.parse().map_err(|_| REFUSED)?;
            Ok((
                Position {
                    txid,
                    seq: row.try_get(1)?,
                },
                row.try_get(2)?,
            ))
        })
        .collect()
}

/// A count and an upper bound cannot distinguish a different interior
/// position. Page over the same ordered snapshot as the exposure scan.
async fn positions(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    snapshot: &ExposureSnapshot,
) -> Result<([u8; 32], Summary), JournalReadError> {
    let c = snapshot.highwater.covered_cut.ok_or(REFUSED)?;
    let mut last = JournalPos::new(c.txid, c.seq);
    let mut hash = start(last);
    let mut times = Rows::new(std::io::sink(), 1, c, 0).map_err(|_| REFUSED)?;
    let mut left = snapshot.suffix.count;
    while left != 0 {
        for (point, at) in page(tx, last).await? {
            let pos = JournalPos::new(point.txid, point.seq);
            if pos <= last {
                return Err(REFUSED);
            }
            left = left.checked_sub(1).ok_or(REFUSED)?;
            append(&mut hash, pos);
            times = times.append(point, at).map_err(|_| REFUSED)?;
            last = pos;
        }
    }
    if snapshot.frozen_cut.position.map(|p| (p.txid, p.seq)) != Some((last.txid, last.seq)) {
        return Err(REFUSED);
    }
    Ok((
        hash.finalize().into(),
        times.finish().map_err(|_| REFUSED)?.1,
    ))
}

/// The held repeatable-read snapshot cannot see a new history row or
/// a changed suffix committed while a producer ran. Observe again on a
/// second session while the original pause and mirror stay locked.
pub(crate) async fn compare_current(
    journal: &PgPool,
    cursor: Cursor,
    witness: &Witness,
    snapshot: &ExposureSnapshot,
) -> Result<(), JournalReadError> {
    if journal.options().get_max_connections() < 2 {
        return Err(REFUSED);
    }
    let current = hold(journal, cursor).await?;
    if current.witness != *witness || current.snapshot != *snapshot {
        return Err(REFUSED);
    }
    current.release().await
}

pub(crate) struct Hold {
    pub flush_lsn: u64,
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    witness: Witness,
    snapshot: ExposureSnapshot,
}

/// Demand a fresh round trip on the very connection holding the lock.
/// A periodic keepalive alone cannot catch a disconnect between ticks.
pub(crate) struct Recheck(mpsc::Sender<oneshot::Sender<()>>);

impl Recheck {
    /// For a file operation on a blocking thread. If the enclosing
    /// monitor is cancelled, neither a queued nor a new request can pass.
    pub(crate) fn blocking_confirm(&self) -> Result<(), JournalReadError> {
        let (ack, done) = oneshot::channel();
        self.0.blocking_send(ack).map_err(|_| REFUSED)?;
        done.blocking_recv().map_err(|_| REFUSED)
    }

    pub async fn confirm(&self) -> Result<(), JournalReadError> {
        let (ack, done) = oneshot::channel();
        self.0.send(ack).await.map_err(|_| REFUSED)?;
        done.await.map_err(|_| REFUSED)
    }
}

impl Hold {
    /// Compare the actual worker cursor in this very snapshot, keeping
    /// its row locked until the second control-plane read has finished.
    /// At this stage the mirror must agree with the completed replay.
    pub(crate) async fn require_worker_cut(&mut self) -> Result<(), JournalReadError> {
        let facts = super::rollback::locked_facts(&mut self.tx)
            .await
            .map_err(|_| REFUSED)?;
        let cut = self.snapshot.frozen_cut;
        let end = cut.position.ok_or(REFUSED)?;
        let parent = self.snapshot.highwater.covered_cut.ok_or(REFUSED)?;
        if cut.origin != self.witness.cursor.origin
            || cut.origin.epoch != 1
            || facts.origin.dataset_id != cut.origin.dataset_id
            || facts.origin.activation_id != cut.origin.activation_id
            || facts.epoch != cut.origin.epoch
            || facts.cursor_epoch != facts.epoch
            || facts.cursor_origin != facts.origin
            || facts.cursor_position.map(|p| (p.txid, p.seq)) != Some((end.txid, end.seq))
            || facts.cursor_closed_h.is_none_or(|h| h <= end.txid)
            || facts.cursor_processed_until.is_none()
            || facts.highwater_position.map(|p| (p.txid, p.seq)) != Some((parent.txid, parent.seq))
            || facts
                .highwater_closed_h
                .is_none_or(|h| h.to_string() != self.witness.closed_h)
        {
            return Err(REFUSED);
        }
        Ok(())
    }

    /// The failover role ends an idle transaction after five seconds.
    /// Keep both the snapshot session and the independent worker key
    /// alive throughout the exchange. Never reconnect after a loss.
    pub async fn monitor<T>(
        &mut self,
        leader: &mut CursorLead,
        work: impl AsyncFnOnce(&Witness, &ExposureSnapshot, Recheck) -> T,
    ) -> Result<T, JournalReadError> {
        check_connection(&mut self.tx, leader).await?;
        let (request, mut checks) = mpsc::channel(1);
        let future = work(&self.witness, &self.snapshot, Recheck(request));
        tokio::pin!(future);
        loop {
            tokio::select! {
                biased;
                Some(ack) = checks.recv() => {
                    check_connection(&mut self.tx, leader).await?;
                    ack.send(()).map_err(|_| REFUSED)?;
                }
                _ = sleep(Duration::from_secs(1)) => check_connection(&mut self.tx, leader).await?,
                result = &mut future => {
                    check_connection(&mut self.tx, leader).await?;
                    return Ok(result);
                }
            }
        }
    }

    pub async fn release(self) -> Result<(), JournalReadError> {
        self.tx.commit().await?;
        Ok(())
    }
}

async fn check_connection(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    leader: &mut CursorLead,
) -> Result<(), JournalReadError> {
    if !tx.is_in_transaction() {
        return Err(REFUSED);
    }
    timeout(Duration::from_secs(2), async {
        tokio::try_join!(tx.ping(), leader.ping())
    })
    .await
    .map_err(|_| REFUSED)??;
    Ok(())
}

fn candidate(
    volume: Uuid,
    slot: Option<String>,
    target: Option<Uuid>,
    assignment: Option<Uuid>,
) -> Result<Option<(Uuid, Uuid)>, JournalReadError> {
    if volume.is_nil() {
        return Err(REFUSED);
    }
    match (slot.as_deref(), target, assignment) {
        (None, None, None) => Ok(None),
        (Some("slot_b"), Some(other), Some(id))
            if !other.is_nil() && other != volume && !id.is_nil() =>
        {
            Ok(Some((other, id)))
        }
        _ => Err(REFUSED),
    }
}

pub(crate) async fn hold(journal: &PgPool, cursor: Cursor) -> Result<Hold, JournalReadError> {
    hold_at(journal, cursor, None).await
}

pub(crate) async fn after_worker(
    journal: &PgPool,
    cut: Cursor,
    prior: DateTime<Utc>,
) -> Result<Hold, JournalReadError> {
    let held = hold_at(journal, cut, Some(prior)).await?;
    if held.snapshot.frozen_cut != cut {
        return Err(REFUSED);
    }
    Ok(held)
}

pub(crate) async fn compare_worker(
    journal: &PgPool,
    prior: DateTime<Utc>,
    witness: &Witness,
    snapshot: &ExposureSnapshot,
) -> Result<(), JournalReadError> {
    let current = after_worker(journal, snapshot.frozen_cut, prior).await?;
    if current.witness != *witness || current.snapshot != *snapshot {
        return Err(REFUSED);
    }
    current.release().await
}

/// Every archived mirror update must be a confirmation of the single
/// frozen cut. The SQL maps an unexpected origin or position to NULL.
/// A later (otherwise correct) update cannot hide a prior mismatch.
fn confirmed_mirrors(
    times: Vec<Option<DateTime<Utc>>>,
    prior: DateTime<Utc>,
    current: DateTime<Utc>,
) -> Result<Vec<DateTime<Utc>>, JournalReadError> {
    let times = times
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or(REFUSED)?;
    if times.len() > 4096
        || times.last() != Some(&current)
        || times.first().is_none_or(|first| *first <= prior)
        || times.windows(2).any(|p| p[0] >= p[1])
    {
        return Err(REFUSED);
    }
    Ok(times)
}

async fn hold_at(
    journal: &PgPool,
    cursor: Cursor,
    prior: Option<DateTime<Utc>>,
) -> Result<Hold, JournalReadError> {
    cursor.validate().map_err(|_| REFUSED)?;
    let origin = cursor.origin;
    let pos = cursor.position.ok_or(REFUSED)?;
    if origin.epoch != 1 {
        return Err(REFUSED);
    }
    let mut tx = journal.begin().await?;
    // FOR SHARE is not allowed in a READ ONLY transaction. No writes or
    // allocator calls are made here. Refuse concurrent transitions promptly.
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    #[rustfmt::skip]
    let row=if prior.is_some(){
        sqlx::query("SELECT m.incarnation, m.maint_paused_at, m.designated_target, m.target_incarnation, m.assignment_id, l.at, h.closed_h::text, h.exposure_continuity_sha256, ARRAY(SELECT CASE WHEN (p.dataset_id,p.activation_id,p.epoch,p.txid,p.seq)=(l.dataset_id,l.activation_id,l.epoch,l.txid,l.seq) THEN p.at END FROM journal.ledger_position_history p ORDER BY p.at LIMIT 4097) FROM journal.journal_meta m CROSS JOIN journal.ledger_position l CROSS JOIN journal.processing_highwater h WHERE m.singleton AND l.singleton AND h.singleton AND session_user='failover' AND current_user='failover' AND pg_catalog.current_setting('row_security')='off' AND NOT pg_catalog.pg_is_in_recovery() AND m.phase='active' AND m.active_slot='slot_a' AND m.generation=1 AND m.epoch=1 AND m.operation_id IS NULL AND m.maint_paused_at IS NOT NULL AND m.dataset_id=$1 AND m.activation_id=$2 AND (l.dataset_id,l.activation_id,l.epoch)=(m.dataset_id,m.activation_id,m.epoch) AND l.txid::text=$3 AND l.seq=$4 AND NOT EXISTS (SELECT 1 FROM journal.generation_lineage) FOR SHARE OF m,l NOWAIT")
        .bind(origin.dataset_id).bind(origin.activation_id)
        .bind(pos.txid.to_string()).bind(pos.seq)
        .fetch_optional(&mut *tx).await?.ok_or(REFUSED)?
    } else {
        sqlx::query("SELECT m.incarnation, m.maint_paused_at, m.designated_target, m.target_incarnation, m.assignment_id, l.at, h.closed_h::text, h.exposure_continuity_sha256 FROM journal.journal_meta m CROSS JOIN journal.ledger_position l CROSS JOIN journal.processing_highwater h WHERE m.singleton AND l.singleton AND h.singleton AND session_user='failover' AND current_user='failover' AND pg_catalog.current_setting('row_security')='off' AND NOT pg_catalog.pg_is_in_recovery() AND m.phase='active' AND m.active_slot='slot_a' AND m.generation=1 AND m.epoch=1 AND m.operation_id IS NULL AND m.maint_paused_at IS NOT NULL AND m.dataset_id=$1 AND m.activation_id=$2 AND (l.dataset_id,l.activation_id,l.epoch)=(m.dataset_id,m.activation_id,m.epoch) AND l.txid::text=$3 AND l.seq=$4 AND NOT EXISTS (SELECT 1 FROM journal.ledger_position_history) AND NOT EXISTS (SELECT 1 FROM journal.generation_lineage) FOR SHARE OF m,l NOWAIT")
        .bind(origin.dataset_id).bind(origin.activation_id)
        .bind(pos.txid.to_string()).bind(pos.seq)
        .fetch_optional(&mut *tx).await?.ok_or(REFUSED)?
    };
    let mirrored_at: DateTime<Utc> = row.try_get(5)?;
    let history = if let Some(at) = prior {
        confirmed_mirrors(row.try_get(8)?, at, mirrored_at)?
    } else {
        Vec::new()
    };
    let volume = row.try_get(0)?;
    let snapshot = exposure::read_in(&mut tx, origin).await?;
    let (suffix_positions, suffix_times) = positions(&mut tx, &snapshot).await?;
    let physical = super::coverage::image(&mut tx, false).await?;
    let witness = Witness {
        cursor,
        identity: physical.identity,
        exposure_sha256: Sha256::digest(serde_json::to_vec(&snapshot).map_err(|_| REFUSED)?).into(),
        volume,
        paused_at: row.try_get(1)?,
        candidate: candidate(volume, row.try_get(2)?, row.try_get(3)?, row.try_get(4)?)?,
        mirrored_at,
        history,
        closed_h: row.try_get(6)?,
        suffix_positions,
        suffix_times,
        partitions: partitions(&mut tx).await?,
        continuity: row
            .try_get::<Vec<u8>, _>(7)?
            .try_into()
            .map_err(|_| REFUSED)?,
    };
    Ok(Hold {
        flush_lsn: physical.flush,
        tx,
        witness,
        snapshot,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_sequence_of_confirmations_reaches_the_current_mirror() {
        let at = |n| DateTime::from_timestamp_micros(n).expect("time");
        let a = Some(at(1));
        let b = Some(at(2));
        for rows in [
            vec![],
            vec![a],
            vec![None, b],
            vec![b, b],
            vec![Some(at(0)), b],
            vec![b, a, b],
        ] {
            assert!(confirmed_mirrors(rows, at(0), at(2)).is_err());
        }
        let sequence = |n| (1..=n).map(|i| Some(at(i))).collect();
        assert_eq!(
            confirmed_mirrors(sequence(4096), at(0), at(4096))
                .expect("full")
                .len(),
            4096
        );
        assert!(confirmed_mirrors(sequence(4097), at(0), at(4097)).is_err());
    }

    #[tokio::test]
    async fn a_prior_ack_cannot_authorize_a_create_after_monitor_loss() {
        let (send, mut receive) = mpsc::channel(1);
        let guard = Recheck(send);
        let write = tokio::task::spawn_blocking(move || {
            assert!(guard.blocking_confirm().is_ok());
            // Losing the channel while a request is pending must fail the
            // pending create, and all later creates in this blocking task.
            assert!(guard.blocking_confirm().is_err());
            assert!(guard.blocking_confirm().is_err());
        });
        let first = receive.recv().await.expect("first create");
        first.send(()).expect("live writer");
        let second = receive.recv().await.expect("second create");
        drop(receive);
        drop(second);
        write.await.expect("blocking task");
    }

    #[test]
    fn a_standby_assignment_is_optional_but_must_be_complete_and_distinct() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let id = Uuid::from_u128(3);
        assert_eq!(candidate(a, None, None, None), Ok(None));
        assert_eq!(
            candidate(a, Some("slot_b".into()), Some(b), Some(id)),
            Ok(Some((b, id)))
        );
        for (slot, target, assignment) in [
            ("slot_a", Some(b), Some(id)),
            ("slot_b", None, Some(id)),
            ("slot_b", Some(a), Some(id)),
            ("slot_b", Some(b), None),
            ("slot_b", Some(b), Some(Uuid::nil())),
            ("slot_b", Some(Uuid::nil()), Some(id)),
        ] {
            assert!(candidate(a, Some(slot.into()), target, assignment).is_err());
        }
        assert!(candidate(Uuid::nil(), None, None, None).is_err());
        assert!(candidate(a, None, Some(b), Some(id)).is_err());
    }
}
