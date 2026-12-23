//! The one entrypoint ancestry → rebase → `ledger_set_epoch` (3-03 handoff
//! п. 4, 4-07 S12). The position math is the shared core of
//! `metrilark_metering::restore_position`; this module is the only caller of
//! the ledger epoch CAS, so the processed-ancestry check cannot be skipped.
//!
//! The receipt of the processed ancestry is also the receipt the CAS
//! records: without one there is nothing to pass to `ledger_set_epoch`.
//!
//! [`restore_ledger`] then mirrors the rebased cursor on journal-pg; it is the
//! only caller of the restore mirror (3-03 handoff п. 3). The journal pool is
//! the `failover` login; maintenance must be paused (`maint_paused_at`), which
//! [`restore_ledger`] checks before the CAS and under a share lock in the mirror.

use super::allocator::{AllocatorError, ControlPlaneReadback, Reserved};
use crate::fencing::evidence::{Certificate, CertificateKind};
use crate::restore::cp_failover::ledger_epoch::{self, EpochChange, LedgerCursor, StoredOperation};
use crate::restore::cp_failover::{Failover, FailoverError};
use crate::restore::journal::mirror::{self, MirrorError};
use chrono::{DateTime, Utc};
use metrilark_metering::restore_position::{
    ConsumerCursor, JournalPos, RestoreOrigin, RestorePositionError, VerifiedCut, rebase_position,
    refuse_forced_advance_below_c, restore_floor_requires_processed_ancestry,
};
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

/// The authenticated receipt of the processed origin and its ancestry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AncestryReceipt {
    pub id: Uuid,
    pub sha256: [u8; 32],
}

/// One ledger rebase of a promote or a restore.
#[derive(Debug, Clone)]
pub struct LedgerRebase {
    /// Stable across retries of the same restore step.
    pub operation_id: Uuid,
    pub cut: VerifiedCut,
    /// `None` is a bare restore floor: refused before any database call.
    pub ancestry: Option<AncestryReceipt>,
    pub target_epoch: i32,
}

/// The ledger cursor after a committed and read-back CAS. Only this module
/// builds it; the journal mirror step takes it as its input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LedgerRebased {
    operation_id: Uuid,
    cursor: LedgerCursor,
}

impl LedgerRebased {
    pub fn operation_id(&self) -> Uuid {
        self.operation_id
    }

    pub fn origin(&self) -> RestoreOrigin {
        self.cursor.origin
    }

    pub fn epoch(&self) -> i32 {
        self.cursor.epoch
    }

    pub fn position(&self) -> Option<JournalPos> {
        self.cursor.position
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RebaseError {
    #[error(transparent)]
    Position(#[from] RestorePositionError),
    #[error(transparent)]
    Failover(#[from] FailoverError),
    #[error("ledger_cursor read back differs from the rebase target")]
    ReadbackMismatch,
}

#[derive(Debug, Error)]
pub enum RestoreLedgerError {
    #[error(transparent)]
    Rebase(#[from] RebaseError),
    /// The control plane is rebased; a retry with the same operation replays
    /// the stored CAS and writes the mirror again.
    #[error(transparent)]
    Mirror(#[from] MirrorError),
}

/// Step 8 for a promoted survivor. Only use the actor's authenticated,
/// post-promotion cut and certificate. Never accept these from command flags.
#[derive(Debug)]
pub struct LedgerReadback<'a> {
    failover: &'a Failover,
    journal: &'a PgPool,
    request: &'a LedgerRebase,
    certificate: &'a Certificate,
    at: DateTime<Utc>,
}

mod coverage;

impl<'a> LedgerReadback<'a> {
    /// Check the entire immutable proof before acquiring DB locks. Retain
    /// immutable borrows of exactly the request and certificate checked.
    pub fn from_proof(
        failover: &'a Failover,
        journal: &'a PgPool,
        request: &'a LedgerRebase,
        certificate: &'a Certificate,
        at: DateTime<Utc>,
        replay_lsn: u64,
        proof: impl std::io::BufRead,
    ) -> Result<Self, AllocatorError> {
        coverage::check(request, certificate, replay_lsn, proof)
            .ok_or(AllocatorError::Refused("suffix_proof_invalid"))?;
        Ok(Self {
            failover,
            journal,
            request,
            certificate,
            at,
        })
    }

    fn bound(&self, child: &Reserved) -> bool {
        let c = self.certificate;
        let cut = self.request.cut.cut();
        self.request.operation_id == child.operation
            && self.request.target_epoch == child.generation
            && child.generation > 1
            && cut.child.dataset_id == child.dataset
            && cut.child.activation_id == child.activation
            && cut.parent.activation_id != child.activation
            && c.kind == CertificateKind::MonotoneProcessed
            && c.within_cap()
            && c.check_shape().is_ok()
            && self.request.ancestry
                == Some(AncestryReceipt {
                    id: c.receipt_id,
                    sha256: c.receipt_sha256,
                })
            && c.surviving_txid
                .as_ref()
                .and_then(|v| v.parse::<u64>().ok())
                == Some(cut.certified.txid)
            && c.surviving_seq == Some(cut.certified.seq)
            && u64::try_from(cut.suffix.len()) == Ok(c.coverage_rows)
    }
}

impl ControlPlaneReadback for LedgerReadback<'_> {
    async fn verified(&mut self, child: &Reserved) -> Result<bool, AllocatorError> {
        if !self.bound(child) {
            return Ok(false);
        }
        let unavailable = AllocatorError::Journal("ledger_readback_unavailable");
        // Preserve the maintenance lock through the CP commit. A lost
        // reply leaves a pending generation, resumable by the same CAS.
        let mut tx = self.journal.begin().await.map_err(|_| unavailable)?;
        let parent = self.request.cut.cut().parent.activation_id;
        if !mirror::pending_lineage(&mut tx, child, parent, self.certificate)
            .await
            .map_err(|_| unavailable)?
        {
            return Ok(false);
        }
        let rebased = rebase_ledger(self.failover, self.request)
            .await
            .map_err(|_| AllocatorError::Refused("ledger_rebase_failed"))?;
        mirror::write_mirror(&mut tx, &rebased, self.at)
            .await
            .map_err(|_| unavailable)?;
        tx.commit().await.map_err(|_| unavailable)?;
        // Read after COMMIT, not just the values we wrote in the transaction.
        let mut tx = self.journal.begin().await.map_err(|_| unavailable)?;
        let matches = mirror::pending_lineage(&mut tx, child, parent, self.certificate)
            .await
            .map_err(|_| unavailable)?
            && mirror::mirror_matches(&mut tx, &rebased)
                .await
                .map_err(|_| unavailable)?
            && ledger_epoch::read_cursor(self.failover.pool())
                .await
                .map_err(|_| AllocatorError::Refused("ledger_cursor_unavailable"))?
                == rebased.cursor;
        tx.commit().await.map_err(|_| unavailable)?;
        Ok(matches)
    }
}

/// The restore entrypoint: ancestry → rebase → `ledger_set_epoch` →
/// readback, then the journal mirror of the rebased cursor.
pub async fn restore_ledger(
    failover: &Failover,
    journal: &PgPool,
    request: &LedgerRebase,
    at: DateTime<Utc>,
) -> Result<LedgerRebased, RestoreLedgerError> {
    // S12 binding: the CLI pauses journal maintenance before this step; the
    // check runs before the CAS and again, locked, inside the mirror.
    mirror::maintenance_paused(journal).await?;
    let rebased = rebase_ledger(failover, request).await?;
    mirror::apply_restored_mirror(journal, &rebased, at).await?;
    Ok(rebased)
}

/// Rebases the control-plane ledger cursor onto the child of a verified cut.
///
/// A retry with the same `operation_id` after a lost answer replays the
/// stored expected/target pair: the function returns without a second write
/// and the readback still has to match.
pub async fn rebase_ledger(
    failover: &Failover,
    request: &LedgerRebase,
) -> Result<LedgerRebased, RebaseError> {
    restore_floor_requires_processed_ancestry(request.ancestry.is_some())?;
    let Some(receipt) = request.ancestry else {
        return Err(RestorePositionError::RestoreFloorNotCertificate.into());
    };
    let pool = failover.pool();
    let stored = ledger_epoch::stored_operation(pool, request.operation_id).await?;
    let StoredOperation { expected, target } = match stored {
        Some(stored) => {
            if plan(&stored.expected, request)? != stored {
                return Err(RebaseError::ReadbackMismatch);
            }
            stored
        }
        None => plan(&ledger_epoch::read_cursor(pool).await?, request)?,
    };
    let change = EpochChange {
        operation_id: request.operation_id,
        expected: &expected,
        target: &target,
        receipt_id: receipt.id,
        receipt_sha256: &receipt.sha256,
    };
    ledger_epoch::set_epoch(pool, change).await?;
    if ledger_epoch::read_cursor(pool).await? != target {
        return Err(RebaseError::ReadbackMismatch);
    }
    Ok(LedgerRebased {
        operation_id: request.operation_id,
        cursor: target,
    })
}

/// Record a first-generation same-position CAS under the caller's pause
/// lock. The caller has checked the durable body, the mirror and both
/// nodes. Reject any race against that exact independently read cursor.
pub(crate) async fn bind_unchanged(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request: &LedgerRebase,
    current: &LedgerCursor,
) -> Result<(), RebaseError> {
    let receipt = request.ancestry.ok_or(RebaseError::ReadbackMismatch)?;
    if request.operation_id.is_nil()
        || receipt.id.is_nil()
        || receipt.sha256 == [0; 32]
        || current.epoch != 1
        || current.position.is_none()
        || plan(current, request)?.target != *current
        || ledger_epoch::stored_operation_in(tx, request.operation_id)
            .await?
            .is_some()
    {
        return Err(RebaseError::ReadbackMismatch);
    }
    ledger_epoch::set_epoch_in(
        tx,
        EpochChange {
            operation_id: request.operation_id,
            expected: current,
            target: current,
            receipt_id: receipt.id,
            receipt_sha256: &receipt.sha256,
        },
    )
    .await?;
    Ok(())
}

/// Verify a *previously committed* same-origin operation under the restore
/// pause. Never manufacture a cut or run an initial CAS on this path.
pub(crate) async fn confirm_unchanged(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request: &LedgerRebase,
) -> Result<(), RebaseError> {
    let receipt = request.ancestry.ok_or(RebaseError::ReadbackMismatch)?;
    compare_unchanged(tx, request.operation_id, receipt, Some(request)).await
}

/// Steps 7 and 8 already validated the cut and sealed the receipt. The
/// remote operator can only recheck that same completed operation. The
/// comparison runs in a rolled-back savepoint and cannot perform a bind.
pub(crate) async fn confirm_recorded(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    operation_id: Uuid,
    receipt: AncestryReceipt,
) -> Result<(), RebaseError> {
    compare_unchanged(tx, operation_id, receipt, None).await
}

async fn compare_unchanged(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    operation_id: Uuid,
    receipt: AncestryReceipt,
    request: Option<&LedgerRebase>,
) -> Result<(), RebaseError> {
    let stored = ledger_epoch::stored_operation_in(tx, operation_id)
        .await?
        .ok_or(RebaseError::ReadbackMismatch)?;
    if operation_id.is_nil()
        || receipt.id.is_nil()
        || receipt.sha256 == [0; 32]
        || stored.expected != stored.target
        || stored.expected.epoch != 1
        || stored.expected.position.is_none()
        || match request {
            Some(request) => plan(&stored.expected, request)? != stored,
            None => false,
        }
        || ledger_epoch::read_cursor_in(tx).await? != stored.target
    {
        return Err(RebaseError::ReadbackMismatch);
    }
    compare_receipt_at(tx, operation_id, receipt, &stored, stored.target).await
}

/// Only the post-replay audit may observe the exact completed cut.
/// The saved CAS inputs and receipt must still match the original operation.
pub(crate) async fn confirm_replayed(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    operation_id: Uuid,
    receipt: AncestryReceipt,
    completed: LedgerCursor,
) -> Result<(), RebaseError> {
    let stored = ledger_epoch::stored_operation_in(tx, operation_id)
        .await?
        .ok_or(RebaseError::ReadbackMismatch)?;
    if operation_id.is_nil()
        || receipt.id.is_nil()
        || receipt.sha256 == [0; 32]
        || stored.expected != stored.target
        || stored.target.epoch != 1
        || stored.target.position.is_none()
        || completed.origin != stored.target.origin
        || completed.epoch != stored.target.epoch
        || completed.position < stored.target.position
        || ledger_epoch::read_cursor_in(tx).await? != completed
    {
        return Err(RebaseError::ReadbackMismatch);
    }
    compare_receipt_at(tx, operation_id, receipt, &stored, completed).await
}

async fn compare_receipt_at(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    operation_id: Uuid,
    receipt: AncestryReceipt,
    stored: &StoredOperation,
    current: LedgerCursor,
) -> Result<(), RebaseError> {
    ledger_epoch::compare_epoch(
        tx,
        EpochChange {
            operation_id,
            expected: &stored.expected,
            target: &stored.target,
            receipt_id: receipt.id,
            receipt_sha256: &receipt.sha256,
        },
    )
    .await?;
    if ledger_epoch::read_cursor_in(tx).await? != current {
        return Err(RebaseError::ReadbackMismatch);
    }
    Ok(())
}

/// Expected = the cursor as read; target = its piecewise rebase onto the child.
fn plan(current: &LedgerCursor, request: &LedgerRebase) -> Result<StoredOperation, RebaseError> {
    let cut = request.cut.cut();
    let unchanged = cut.parent == cut.child;
    let increment = i32::from(!unchanged);
    if current.epoch < 1 || current.epoch.checked_add(increment) != Some(request.target_epoch) {
        return Err(RestorePositionError::OriginClosed.into());
    }
    let source = ConsumerCursor {
        origin: current.origin,
        position: current.position,
        // The ledger cursor has no accepted_at; time pruning is not its concern.
        accepted_at_present: true,
    };
    refuse_forced_advance_below_c(&source, cut)?;
    let normalized = rebase_position(&source, cut)?;
    if unchanged && normalized.position != current.position {
        return Err(RestorePositionError::OriginClosed.into());
    }
    Ok(StoredOperation {
        expected: *current,
        target: LedgerCursor {
            origin: normalized.origin,
            epoch: request.target_epoch,
            position: normalized.position,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_metering::restore_position::{FrozenCutView, ProofCapture, SuffixCoverage};

    fn origin(activation: u128) -> RestoreOrigin {
        RestoreOrigin {
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(activation),
        }
    }

    fn request(ancestry: Option<AncestryReceipt>) -> LedgerRebase {
        let cut = FrozenCutView {
            parent: origin(1),
            child: origin(2),
            certified: JournalPos::new(90, 90),
            suffix: vec![JournalPos::new(110, 110)],
        };
        let proof = ProofCapture::Complete {
            body_bytes: 64,
            rows: 1,
        };
        LedgerRebase {
            operation_id: Uuid::from_u128(7),
            cut: VerifiedCut::verify(cut, SuffixCoverage::Complete, proof).expect("cut"),
            ancestry,
            target_epoch: 2,
        }
    }

    fn cursor(activation: u128, at: u64) -> LedgerCursor {
        LedgerCursor {
            origin: origin(activation),
            epoch: 1,
            position: Some(JournalPos::new(at, i64::try_from(at).expect("small"))),
        }
    }

    #[test]
    fn unchanged_journal_preserves_both_epoch_and_position() {
        let mut req = request(None);
        let mut view = req.cut.cut().clone();
        view.child = view.parent;
        req.cut = VerifiedCut::verify(
            view,
            SuffixCoverage::Complete,
            ProofCapture::Complete {
                body_bytes: 64,
                rows: 1,
            },
        )
        .expect("cut");
        assert!(plan(&cursor(1, 80), &req).is_err());
        req.target_epoch = 1;
        let saved = plan(&cursor(1, 80), &req).expect("live");
        assert_eq!(saved.expected, saved.target);
        assert!(plan(&cursor(1, 150), &req).is_err());
    }

    #[test]
    fn plan_rebases_the_read_cursor_onto_the_child() {
        let request = request(None);
        let planned = plan(&cursor(1, 150), &request).expect("plan");
        assert_eq!(planned.expected, cursor(1, 150));
        assert_eq!(planned.target.origin, origin(2));
        assert_eq!(planned.target.epoch, 2);
        assert_eq!(planned.target.position, Some(JournalPos::new(110, 110)));
        let mut stale = cursor(1, 150);
        stale.epoch = 3;
        assert_eq!(
            plan(&stale, &request),
            Err(RebaseError::Position(RestorePositionError::OriginClosed))
        );
        let below = plan(&cursor(1, 80), &request).expect("p < C kept");
        assert_eq!(below.target.position, Some(JournalPos::new(80, 80)));
        // A cursor already on the child, or a foreign one, is not a source.
        for foreign in [cursor(2, 150), cursor(9, 150)] {
            assert_eq!(
                plan(&foreign, &request),
                Err(RebaseError::Position(RestorePositionError::OriginClosed))
            );
        }
    }
}
