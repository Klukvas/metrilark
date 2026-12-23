//! Steps 7 and 8 and the no-gap decision in step 9 for an already
//! normalized, unchanged first generation.
//! Only BindLedger may create a same-position CAS. No allocator, mirror,
//! epoch or admission change is performed here.
use super::{
    ArchivePlan, CLOSED, Failover, FailoverError, LiveInspection, Locked, REFUSED, ReceiptRef, Run,
    Stage, Uuid, archive, audit, live,
};
use crate::host::{
    cut_store::{Stored, selection::wire::ReadbackPin},
    recovery::Endpoint,
};
use crate::restore::{
    core::rebase::{self, LedgerRebase},
    cp_failover::ledger_epoch,
    journal::{exposure::ExposureSnapshot, live::Witness, rollback::CursorLead},
};
use chrono::{DateTime, Utc};
use metrilark_ingestion::budget_sampler::seed::Cursor;
use metrilark_metering::restore_capture::RecoverySeal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveStep {
    /// Record the independently verified unchanged position and file
    /// receipt. This does not mark either step 7 or step 8 as complete.
    BindLedger,
    /// Validate the prior CP CAS and the committed same-activation mirror.
    Source,
    /// Re-observe the source on both nodes without reserving a generation.
    Unchanged,
    /// Record the retained interval for the ordinary worker. This keeps
    /// the maintenance pause and does not report replay as complete.
    ReplayPending,
}

type Hash = [u8; 32];

/// A fresh readback is mandatory on every invocation, including retries.
#[derive(Debug)]
pub struct LiveRecovery<'a> {
    pub request: &'a LedgerRebase,
    pub stored: Stored<'a>,
}

fn digest(kind: &[u8], data: &impl Serialize) -> Result<Hash, FailoverError> {
    let mut hash = Sha256::new()
        .chain_update(b"metrilark-restore-origin-v1\0")
        .chain_update(kind);
    serde_json::to_writer(&mut hash, data).map_err(|_| REFUSED)?;
    Ok(hash.finalize().into())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Epoch {
    operation_id: Uuid,
    pause: Uuid,
    event: Uuid,
    at: DateTime<Utc>,
    receipt: Uuid,
    cursor: Cursor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Observation {
    pub cursor: Cursor,
    pub volume: Uuid,
    pub gap: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replay_through: Option<Cursor>,
    pub archive: Option<ReceiptRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger: Option<Hash>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_cut: Option<Hash>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) quiet: Option<crate::host::recovery::QuietPin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) mirror_at: Option<DateTime<Utc>>,
    evidence: Hash,
    certificate: Hash,
}

impl Observation {
    fn certificate(seal: &RecoverySeal) -> Result<Hash, FailoverError> {
        // Snapshot identities vary across reads. Every certified bound must agree.
        let mut stable = seal.clone();
        stable.snapshot_sha256 = [0; 32];
        digest(b"certificate", &stable)
    }

    pub(super) fn check_certificate(&self, seal: &RecoverySeal) -> Result<(), FailoverError> {
        if Self::certificate(seal)? != self.certificate {
            return Err(REFUSED);
        }
        Ok(())
    }

    pub(super) fn read(
        cursor: Cursor,
        inspection: &LiveInspection,
        plan: Option<&ArchivePlan>,
        seal: &RecoverySeal,
        witness: &Witness,
        snapshot: &ExposureSnapshot,
    ) -> Result<Self, FailoverError> {
        Ok(Self {
            cursor,
            volume: witness.volume,
            gap: match inspection {
                LiveInspection::Gap(preview) => Some(preview.exposure_id()),
                LiveInspection::Replay { .. } => None,
            },
            replay_through: match inspection {
                LiveInspection::Replay { through, .. } => Some(*through),
                LiveInspection::Gap(_) => None,
            },
            archive: archive::planned(plan)?,
            ledger: None,
            registered_cut: None,
            quiet: None,
            mirror_at: Some(witness.mirrored_at),
            evidence: digest(b"journal", &(witness, snapshot))?,
            certificate: Self::certificate(seal)?,
        })
    }

    pub(super) fn check_journal(
        &self,
        witness: &Witness,
        snapshot: &ExposureSnapshot,
    ) -> Result<(), FailoverError> {
        if self.volume != witness.volume
            || self.mirror_at.is_some_and(|at| at != witness.mirrored_at)
            || self.evidence != digest(b"journal", &(witness, snapshot))?
        {
            return Err(REFUSED);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    operation_id: Uuid,
    pause: Uuid,
    epoch: Epoch,
    observation: Observation,
    ancestry: Hash,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ancestry_sha256: Option<Hash>,
    coverage: Hash,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    readback: Option<ReadbackPin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct History {
    epoch: Epoch,
    source: Option<(Uuid, Source)>,
    unchanged: Option<Uuid>,
}

impl History {
    fn step_eight(&self) -> Result<serde_json::Value, FailoverError> {
        let (first, source) = self.source.as_ref().ok_or(REFUSED)?;
        Ok(
            json!({"operation_id":self.epoch.operation_id,"pause":self.epoch.pause,
            "source":first,"unchanged":digest(b"unchanged",source)?}),
        )
    }

    fn ready(self) -> Result<Ready, FailoverError> {
        let second = self.unchanged.ok_or(REFUSED)?;
        let (first, source) = self.source.ok_or(REFUSED)?;
        let pin = digest(b"confirmed", &(first, second, &source))?;
        Ok(Ready {
            pin,
            observed: source.observation,
            readback: source.readback,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Ready {
    pub pin: Hash,
    pub observed: Observation,
    pub readback: Option<ReadbackPin>,
}

impl Ready {
    pub(super) fn replay(&self) -> Result<Stage, FailoverError> {
        let through = self.observed.replay_through.ok_or(REFUSED)?;
        let from = self.observed.cursor;
        if self.observed.gap.is_some()
            || self.observed.archive.is_some()
            || from.origin != through.origin
            || from.position.is_none()
            || through.position < from.position
            || through.validate().is_err()
        {
            return Err(REFUSED);
        }
        Ok(Stage::ReplayPending {
            origin: self.pin,
            from,
            through,
        })
    }
}

impl Locked {
    /// Read only the original CAS and the exact prefix 7,8. Even one
    /// unrelated rebase or a prior use of this operation invalidates it.
    async fn origin_history(&mut self) -> Result<History, FailoverError> {
        self.optional_origin().await?.ok_or(REFUSED)
    }

    async fn optional_origin(&mut self) -> Result<Option<History>, FailoverError> {
        Box::pin(self.origin_at(None)).await
    }

    // Only the post-worker audit may require the completed cut instead
    // of the original CAS position. The stored CAS itself never changes.
    async fn origin_at(
        &mut self,
        completed: Option<Cursor>,
    ) -> Result<Option<History>, FailoverError> {
        Self::read_origin(
            &mut self.tx,
            self.pause,
            self.operation_id,
            self.opened,
            completed,
        )
        .await
    }

    /// Re-read the same ledger and source history during the later audit
    /// without reacquiring step 9 or weakening its pause requirements.
    pub(super) async fn audit_origin(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        pause: Uuid,
        operation: Uuid,
        opened: Uuid,
        cut: Cursor,
    ) -> Result<Ready, FailoverError> {
        Self::read_origin(tx, pause, operation, Some(opened), Some(cut))
            .await?
            .ok_or(REFUSED)?
            .ready()
    }

    async fn read_origin(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        pause: Uuid,
        op: Uuid,
        opened: Option<Uuid>,
        completed: Option<Cursor>,
    ) -> Result<Option<History>, FailoverError> {
        let rows=sqlx::query!("/*cp:restore_live_events*/ SELECT id,at,action,actor_kind,actor_user_id,target_type,target_id,details FROM public.operator_event WHERE id=$1 OR ((action='ledger.set_epoch' OR (action='restore.run' AND details->>'step' IN ('7','8'))) AND (id>$1 OR target_id=$2 OR details->>'operation_id'=$3 OR details->'result'->>'operation_id'=$3)) ORDER BY id LIMIT 5",pause,op,op.to_string())
            .fetch_all(&mut **tx).await?;
        let [start, tail @ ..] = rows.as_slice() else {
            return Err(REFUSED);
        };
        if start.id != pause
            || start.action != "restore.run"
            || start.details["step"] != "1"
            || start.target_type != "system"
            || start.target_id.is_some()
            || rows
                .iter()
                .any(|e| e.actor_kind != "operator" || e.actor_user_id.is_some() || e.id.is_nil())
            || rows
                .windows(2)
                .any(|p| p[0].id >= p[1].id || p[0].at >= p[1].at)
            || opened.is_some_and(|id| rows.last().is_none_or(|e| e.id >= id))
        {
            return Err(REFUSED);
        }
        let operations=sqlx::query!("/*cp:restore_live_operations*/ SELECT operation_id,created_at FROM public.ledger_rebase_operation WHERE operation_id=$1 OR created_at>=$2 ORDER BY created_at,operation_id LIMIT 2",op,start.at)
            .fetch_all(&mut **tx).await?;
        if tail.is_empty() && operations.is_empty() && opened.is_none() {
            return Ok(None);
        }
        let [epoch, steps @ ..] = tail else {
            return Err(REFUSED);
        };
        if epoch.action != "ledger.set_epoch"
            || epoch.target_type != "ledger"
            || epoch.target_id != Some(op)
            || steps.len() > 2
        {
            return Err(REFUSED);
        }
        let receipt: Uuid =
            serde_json::from_value(epoch.details["receipt_id"].clone()).map_err(|_| REFUSED)?;
        if receipt.is_nil()
            || epoch.details
                != json!({"operation_id":op,"receipt_id":receipt,"expected_epoch":1,"target_epoch":1})
        {
            return Err(REFUSED);
        }
        let [row] = operations.as_slice() else {
            return Err(REFUSED);
        };
        if row.operation_id != op || row.created_at != epoch.at {
            return Err(REFUSED);
        }
        let stored = ledger_epoch::stored_operation_in(tx, op)
            .await?
            .ok_or(REFUSED)?;
        let current = ledger_epoch::read_cursor_in(tx).await?;
        if stored.expected != stored.target
            || match completed {
                None => current != stored.target,
                Some(cut) => live::source_cursor(current)? != cut,
            }
        {
            return Err(REFUSED);
        }
        let cursor = live::source_cursor(stored.target)?;
        let epoch = Epoch {
            operation_id: op,
            pause,
            event: epoch.id,
            at: epoch.at,
            receipt,
            cursor,
        };
        let mut history = History {
            epoch,
            source: None,
            unchanged: None,
        };
        for (i, event) in steps.iter().enumerate() {
            if event.action != "restore.run"
                || event.target_type != "system"
                || event.target_id.is_some()
            {
                return Err(REFUSED);
            }
            if i == 0 {
                let item: Source =
                    serde_json::from_value(event.details["result"].clone()).map_err(|_| REFUSED)?;
                let value = &item.observation;
                if item.operation_id != op
                    || item.pause != pause
                    || item.epoch != history.epoch
                    || value.cursor != cursor
                    || value.volume.is_nil()
                    || value.evidence == [0; 32]
                    || value.certificate == [0; 32]
                    || item.ancestry == [0; 32]
                    || match item.ancestry_sha256 {
                        Some(sha) => {
                            item.readback.is_none()
                                || sha == [0; 32]
                                || item.ancestry != digest(b"ancestry", &(receipt, sha))?
                        }
                        None => false,
                    }
                    || item.coverage == [0; 32]
                    || value
                        .registered_cut
                        .is_some_and(|cut| cut != item.coverage || value.ledger.is_none())
                    || ((value.quiet.is_some() || item.readback.is_some())
                        && value.registered_cut.is_none())
                    || value.gap.is_some_and(|id| id.is_nil())
                    || value.gap.is_some() == value.replay_through.is_some()
                    || value.replay_through.is_some_and(|end| {
                        end.validate().is_err()
                            || end.origin != cursor.origin
                            || end.position < cursor.position
                    })
                    || (value.gap.is_none() && value.archive.is_some())
                    || event.details != json!({"step":"7","result":item})
                {
                    return Err(REFUSED);
                }
                history.source = Some((event.id, item));
            } else {
                if event.details != json!({"step":"8","result":history.step_eight()?}) {
                    return Err(REFUSED);
                }
                history.unchanged = Some(event.id);
            }
        }
        Ok(Some(history))
    }

    pub(super) async fn authorize_source(
        &mut self,
        request: &LedgerRebase,
        stored: &Stored<'_>,
    ) -> Result<Ready, FailoverError> {
        let history = self.origin_history().await?;
        let source = &history.source.as_ref().ok_or(REFUSED)?.1;
        let receipt = stored
            .ledger_receipt(history.epoch.cursor)
            .map_err(|_| REFUSED)?;
        if let Some(pin) = source.readback
            && stored.readback_pin().map_err(|_| CLOSED)? != pin
        {
            return Err(REFUSED);
        }
        if source.observation.ledger != stored.ledger_binding().map_err(|_| CLOSED)?
            || self.operation_id != request.operation_id
            || request.ancestry != Some(receipt)
            || history.epoch.receipt != receipt.id
            || source.coverage != stored.manifest().sha256()
            || source.ancestry != digest(b"ancestry", &(receipt.id, receipt.sha256))?
        {
            return Err(REFUSED);
        }
        let ready = history.ready()?;
        rebase::confirm_unchanged(&mut self.tx, request)
            .await
            .map_err(|_| REFUSED)?;
        Ok(ready)
    }

    pub(super) async fn confirm_registered_epoch(&mut self) -> Result<(), FailoverError> {
        let history = self.origin_history().await?;
        let (_, source) = history.source.as_ref().ok_or(REFUSED)?;
        let receipt = rebase::AncestryReceipt {
            id: history.epoch.receipt,
            sha256: source.ancestry_sha256.ok_or(REFUSED)?,
        };
        rebase::confirm_recorded(&mut self.tx, self.operation_id, receipt)
            .await
            .map_err(|_| REFUSED)
    }

    /// Recheck the recorded CAS at the completed cut. Initial source
    /// operations must still observe the original, pre-replay position.
    pub(super) async fn completed_registration(
        &mut self,
    ) -> Result<(Ready, ReadbackPin), FailoverError> {
        let Some(Stage::Before { live: Some(op), .. }) = self.stages.first() else {
            return Err(REFUSED);
        };
        let cut = op.source.frozen_cut;
        let history = self.origin_at(Some(cut)).await?.ok_or(REFUSED)?;
        let (_, source) = history.source.as_ref().ok_or(REFUSED)?;
        let receipt = rebase::AncestryReceipt {
            id: history.epoch.receipt,
            sha256: source.ancestry_sha256.ok_or(REFUSED)?,
        };
        let current = ledger_epoch::read_cursor_in(&mut self.tx).await?;
        if live::source_cursor(current)? != cut {
            return Err(REFUSED);
        }
        let ready = Self::registration(history.ready()?)?;
        rebase::confirm_replayed(&mut self.tx, self.operation_id, receipt, current)
            .await
            .map_err(|_| REFUSED)?;
        Ok(ready)
    }

    pub(super) async fn registered_source(
        &mut self,
    ) -> Result<(Ready, ReadbackPin), FailoverError> {
        if !matches!(
            self.stages.as_slice(),
            [] | [Stage::Before { live: Some(_), .. }]
        ) {
            return Err(REFUSED);
        }
        archive::history(&mut self.tx, self.pause, None).await?;
        self.registered_ready().await
    }

    pub(super) async fn registered_ready(&mut self) -> Result<(Ready, ReadbackPin), FailoverError> {
        Self::registration(self.live_ready().await?)
    }

    fn registration(ready: Ready) -> Result<(Ready, ReadbackPin), FailoverError> {
        let pin = ready.readback.ok_or(REFUSED)?;
        if ready.observed.cursor.origin.epoch != 1
            || ready.observed.gap.is_none()
            || ready.observed.ledger.is_none()
            || ready.observed.registered_cut.is_none()
            || ready.observed.quiet.is_none()
            || ready.observed.mirror_at.is_none()
        {
            return Err(REFUSED);
        }
        Ok((ready, pin))
    }

    pub(super) async fn live_ready(&mut self) -> Result<Ready, FailoverError> {
        self.origin_history().await?.ready()
    }

    pub(super) async fn completed_origin(&mut self, cut: Cursor) -> Result<Ready, FailoverError> {
        Box::pin(self.origin_at(Some(cut)))
            .await?
            .ok_or(REFUSED)?
            .ready()
    }

    /// Pin the exact accepted prefix around an independent readback.
    /// A replay can observe an existing ledger CAS, never create one.
    pub(super) async fn cut_context(
        &mut self,
        capture: bool,
        result: Option<&super::LiveCut>,
    ) -> Result<Hash, FailoverError> {
        let history = self.optional_origin().await?;
        if capture && (history.is_some() || !self.stages.is_empty()) {
            return Err(REFUSED);
        }
        if self.stages.is_empty() {
            archive::history(&mut self.tx, self.pause, None).await?;
        } else if history.as_ref().is_none_or(|h| h.unchanged.is_none()) {
            return Err(REFUSED);
        }
        if let (Some(h), Some(cut)) = (&history, result) {
            let receipt = cut.request.ancestry.ok_or(REFUSED)?;
            if h.epoch.receipt != receipt.id {
                return Err(REFUSED);
            }
            if let Some((_, source)) = &h.source
                && (source.coverage != cut.manifest.sha256()
                    || source.ancestry != digest(b"ancestry", &(receipt.id, receipt.sha256))?)
            {
                return Err(REFUSED);
            }
            rebase::confirm_unchanged(&mut self.tx, &cut.request)
                .await
                .map_err(|_| REFUSED)?;
        }
        digest(
            b"live-cut-prefix",
            &(
                history,
                &self.stages,
                self.opened,
                self.captured,
                self.applied,
            ),
        )
    }
}

impl Failover {
    /// The caller supplies the original, authenticated
    /// cut from recovery storage, never unverified command-line receipts.
    /// Each step reads both stores and both nodes again, including on retry.
    pub async fn confirm_live_step(
        &self,
        step: LiveStep,
        request: &LedgerRebase,
        stored: Stored<'_>,
        journal: &PgPool,
        endpoint: Endpoint<'_>,
        plan: Option<&ArchivePlan>,
    ) -> Result<(), FailoverError> {
        let id = request.operation_id;
        let receipt = request.ancestry.ok_or(REFUSED)?;
        let mut prior = Locked::acquire(self, id, false).await?;
        if !prior.stages.is_empty()
            && !(step == LiveStep::ReplayPending
                && matches!(prior.stages.as_slice(), [Stage::ReplayPending { .. }]))
        {
            return Err(REFUSED);
        }
        let pause = prior.pause;
        let before = prior.optional_origin().await?;
        if step == LiveStep::ReplayPending {
            if plan.is_some() {
                return Err(REFUSED);
            }
            before.clone().ok_or(REFUSED)?.ready()?.replay()?;
        }
        let previous = prior.opened;
        let cursor = live::source_cursor(ledger_epoch::read_cursor_in(&mut prior.tx).await?)?;
        if stored.proof().header.pause != pause
            || stored.ledger_receipt(cursor).map_err(|_| REFUSED)? != receipt
            || match &before {
                None => step != LiveStep::BindLedger,
                Some(history) => {
                    history.epoch.receipt != receipt.id
                        || history.epoch.cursor != cursor
                        || (step == LiveStep::BindLedger && history.source.is_some())
                        || (step == LiveStep::Unchanged && history.source.is_none())
                }
            }
        {
            return Err(REFUSED);
        }
        prior.tx.commit().await?;
        let mut leader = CursorLead::take(journal).await.map_err(|_| CLOSED)?;
        let (_, mut guard, observation) =
            Box::pin(self.inspect_held(id, journal, endpoint, plan, &mut leader, Some(&stored)))
                .await?;
        if guard.flush_lsn < stored.proof().header.flush_lsn {
            return Err(REFUSED);
        }
        Box::pin(
            guard.monitor(&mut leader, async |witness, snapshot, check| {
                Box::pin(super::step_transaction(
                    &stored,
                    endpoint,
                    Some(&check),
                    async {
                        let proof = stored.proof();
                        let cut = request.cut.cut();
                        if cut.parent != cut.child
                            || cut.parent.dataset_id != observation.cursor.origin.dataset_id
                            || cut.parent.activation_id != observation.cursor.origin.activation_id
                            || !witness.matches_body(proof, cut, id)
                            || observation.cursor != cursor
                        {
                            return Err(REFUSED);
                        }
                        observation.check_journal(witness, snapshot)?;
                        // Reading a full file may take longer than the initial
                        // node probe. Compare a fresh snapshot after the read.
                        crate::restore::journal::live::compare_current(
                            journal, cursor, witness, snapshot,
                        )
                        .await
                        .map_err(|_| CLOSED)?;
                        let mut state = Locked::acquire(self, id, false).await?;
                        if state.pause != pause
                            || state.opened != previous
                            || state.optional_origin().await? != before
                        {
                            return Err(REFUSED);
                        }
                        archive::history(&mut state.tx, state.pause, None).await?;
                        let current = ledger_epoch::read_cursor_in(&mut state.tx).await?;
                        if live::source_cursor(current)? != cursor {
                            return Err(REFUSED);
                        }
                        if before.is_none() {
                            check.confirm().await.map_err(|_| CLOSED)?;
                            rebase::bind_unchanged(&mut state.tx, request, &current)
                                .await
                                .map_err(|_| REFUSED)?;
                        }
                        rebase::confirm_unchanged(&mut state.tx, request)
                            .await
                            .map_err(|_| REFUSED)?;
                        let confirmed = state.origin_history().await?;
                        if confirmed.epoch.cursor != cursor
                            || confirmed.epoch.receipt != receipt.id
                            || before.as_ref().is_some_and(|prior| prior != &confirmed)
                            || (before.is_none() && confirmed.source.is_some())
                        {
                            return Err(REFUSED);
                        }
                        let before = confirmed;
                        let readback = observation
                            .registered_cut
                            .map(|_| stored.readback_pin())
                            .transpose()
                            .map_err(|_| CLOSED)?;
                        let item = Source {
                            readback,
                            operation_id: id,
                            pause: state.pause,
                            epoch: before.epoch.clone(),
                            observation,
                            ancestry_sha256: readback.map(|_| receipt.sha256),
                            ancestry: digest(b"ancestry", &(receipt.id, receipt.sha256))?,
                            coverage: proof.manifest.sha256(),
                        };
                        if before.source.as_ref().is_some_and(|(_, old)| old != &item) {
                            return Err(REFUSED);
                        }
                        check.confirm().await.map_err(|_| CLOSED)?;
                        match step {
                            LiveStep::Source if before.source.is_none() => {
                                audit::step_event(&mut state.tx, Run::Restore, "7", json!(item))
                                    .await?
                            }
                            LiveStep::Unchanged if before.unchanged.is_none() => {
                                audit::step_event(
                                    &mut state.tx,
                                    Run::Restore,
                                    "8",
                                    before.step_eight()?,
                                )
                                .await?
                            }
                            LiveStep::ReplayPending => {
                                let pending = before.ready()?.replay()?;
                                if state.stages.is_empty() {
                                    state.append(pending).await?;
                                } else if state.stages.as_slice() != [pending] {
                                    return Err(REFUSED);
                                }
                            }
                            _ => {}
                        }
                        Ok((state, ()))
                    },
                ))
                .await
            }),
        )
        .await
        .map_err(|_| CLOSED)??;
        guard.release().await.map_err(|_| CLOSED)?;
        leader.release().await;
        Ok(())
    }
}
