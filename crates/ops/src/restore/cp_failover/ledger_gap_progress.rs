//! Step 9 progress is an audit summary, never proof that the actor files
//! are readable or that admission may reopen. The helper commits separately.
//! An interrupted pass can leave fewer helper events than the frozen plan.
use super::{ArtifactKind, Failover, FailoverError, Locked, REFUSED, ReceiptRef, Stage, archive};
use crate::restore::cp_restore::ledger::gap::{CpGapWriter, GapCorrection, GapError, GapSink};
use chrono::{DateTime, Timelike, Utc};
use metrilark_ingestion::journal_readback::hex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Serialize)]
pub struct GapStatus {
    pub operation_id: Uuid,
    pub pause: Uuid,
    pub stage: &'static str,
    pub archive_planned: bool,
    pub inserted: Option<i64>,
    pub skipped: Option<i64>,
    /// None means unconfirmed, including a partial pass.
    pub adjustments: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Adjustment {
    helper: String,
    adjustment_id: Uuid,
    organization_id: Uuid,
    project_id: Uuid,
    hour_utc: DateTime<Utc>,
    units: i64,
}

/// The audit contains the project, organization, hour and amount.
/// The SQL helper rechecks the full key and proof on each exact retry.
pub(super) type EventKey = (Uuid, Uuid, DateTime<Utc>, i64);

fn key(row: &GapCorrection) -> EventKey {
    (
        row.key.organization_id,
        row.key.project_id,
        row.key.hour_utc,
        row.units,
    )
}

impl Adjustment {
    fn key(&self) -> EventKey {
        (
            self.organization_id,
            self.project_id,
            self.hour_utc,
            self.units,
        )
    }
}

type History = BTreeMap<Uuid, Adjustment>;

impl Failover {
    /// Read the audit of an active step under the same pause locks as a
    /// retry. No actor, writer, or new restore event is involved.
    pub async fn gap_status(&self, operation: Uuid) -> Result<GapStatus, FailoverError> {
        let state = Locked::acquire(self, operation, false).await?;
        let archive_planned = match state.stages.first() {
            Some(Stage::Before { inventory, .. }) => inventory.is_some(),
            Some(Stage::ReplayPending { .. }) => false,
            _ => return Err(REFUSED),
        };
        let (inserted, skipped) = match state.stages.get(1) {
            Some(Stage::Loaded {
                inserted, skipped, ..
            }) => (Some(*inserted), Some(*skipped)),
            _ => (None, None),
        };
        let (stage, adjustments) = match state.stages.last().ok_or(REFUSED)? {
            Stage::ReplayPending { .. } => ("replay_pending", None),
            Stage::Before { .. } => ("before", None),
            Stage::Loaded { .. } => ("loaded", None),
            Stage::Captured { .. } => ("captured", None),
            Stage::Applied { adjustments, .. } => ("applied", Some(*adjustments)),
        };
        let status = GapStatus {
            operation_id: operation,
            pause: state.pause,
            stage,
            archive_planned,
            inserted,
            skipped,
            adjustments,
        };
        state.tx.commit().await?;
        Ok(status)
    }
}

fn valid(pin: &ReceiptRef) -> bool {
    !pin.id.is_nil() && pin.sha256 != [0; 32]
}

impl Locked {
    async fn adjustments(&mut self) -> Result<History, FailoverError> {
        let mut history = History::new();
        let mut after = self.pause;
        loop {
            let page = sqlx::query!("/*cp:restore_gap_adjustments*/ SELECT id,target_id,target_type,details FROM public.operator_event WHERE action='restore.run' AND details->>'helper'='ledger_restore_gap' AND id>$1 ORDER BY id LIMIT 512",after).fetch_all(&mut *self.tx).await?;
            let more = page.len() == 512;
            for event in page {
                if event.target_type != "ledger"
                    || event.target_id != Some(self.operation_id)
                    || self.captured.is_none_or(|id| id >= event.id)
                    || self.applied.is_some_and(|id| id <= event.id)
                    || event.id <= after
                {
                    return Err(REFUSED);
                }
                after = event.id;
                let row: Adjustment = serde_json::from_value(event.details).map_err(|_| REFUSED)?;
                if row.adjustment_id.is_nil()
                    || row.organization_id.is_nil()
                    || row.project_id.is_nil()
                    || row.units <= 0
                    || row.hour_utc.minute() != 0
                    || row.hour_utc.second() != 0
                    || row.hour_utc.nanosecond() != 0
                    || history.insert(row.adjustment_id, row).is_some()
                {
                    return Err(REFUSED);
                }
            }
            if !more {
                return Ok(history);
            }
        }
    }

    fn completion(&self, history: &History) -> Result<Stage, FailoverError> {
        let inputs = self.stages.get(..3).ok_or(REFUSED)?;
        let mut hash = Sha256::new()
            .chain_update(b"metrilark-restore-gap-applied-v1\0")
            .chain_update(self.pause.as_bytes())
            .chain_update(self.operation_id.as_bytes());
        serde_json::to_writer(&mut hash, &(inputs, history)).map_err(|_| REFUSED)?;
        Ok(Stage::Applied {
            adjustments: u64::try_from(history.len()).map_err(|_| REFUSED)?,
            sha256: hex(&hash.finalize()),
        })
    }

    pub(super) async fn check_progress(&mut self) -> Result<(), FailoverError> {
        if let Some(Stage::Before {
            source, inventory, ..
        }) = self.stages.first()
        {
            if !valid(source) || inventory.as_ref().is_some_and(|pin| !valid(pin)) {
                return Err(REFUSED);
            }
            if let Some(Stage::Loaded {
                archive,
                inserted,
                skipped,
            }) = self.stages.get(1)
                && archive::receipt(*inventory, *inserted, *skipped)? != *archive
            {
                return Err(REFUSED);
            }
        }
        if let Some(Stage::Captured {
            receipt,
            corrections,
        }) = self.stages.get(2)
        {
            let binding = &receipt.envelope.binding;
            if !corrections.valid()
                || binding.operation_id != self.operation_id
                || binding.kind != ArtifactKind::SeedGapActuals
                || binding.validate().is_err()
                || receipt.envelope.cursor.validate().is_err()
                || !valid(&ReceiptRef::from(&**receipt))
            {
                return Err(REFUSED);
            }
        }
        let history = self.adjustments().await?;
        if let Some(applied) = self.stages.get(3)
            && &self.completion(&history)? != applied
        {
            return Err(REFUSED);
        }
        self.previous = history
            .values()
            .map(|event| (event.adjustment_id, event.key()))
            .collect();
        Ok(())
    }

    /// The dispatcher sends one ordered row at a time. Even with a lost
    /// reply the committed keys must match a prefix, including multiplicity.
    pub(super) fn replay<'a>(
        &'a mut self,
        writer: &'a mut CpGapWriter,
        rows: &[GapCorrection],
        journal: Option<&'a super::Recheck>,
        locks: Option<&'a mut super::StepHold>,
    ) -> Result<Replay<'a>, FailoverError> {
        let prefix = rows.get(..self.previous.len()).ok_or(REFUSED)?;
        if self.applied.is_some() && prefix.len() != rows.len() {
            return Err(REFUSED);
        }
        let mut planned: Vec<_> = prefix.iter().map(key).collect();
        planned.sort_unstable();
        let mut actual: Vec<_> = self.previous.values().copied().collect();
        actual.sort_unstable();
        if planned != actual {
            return Err(REFUSED);
        }
        Ok(Replay {
            writer,
            previous: std::mem::take(&mut self.previous),
            state: self,
            journal,
            locks,
        })
    }

    pub(super) async fn confirm_adjustments(
        &mut self,
        ids: &[Uuid],
        rows: &[GapCorrection],
    ) -> Result<(), FailoverError> {
        if !super::audit::lock_pause(&mut self.tx, "all").await? {
            return Err(REFUSED);
        }
        let history = self.adjustments().await?;
        if ids.len() != rows.len() || history.len() != ids.len() {
            return Err(REFUSED);
        }
        let applied = self.completion(&history)?;
        let mut unmatched = history;
        for (id, row) in ids.iter().zip(rows) {
            let event = unmatched.remove(id).ok_or(REFUSED)?;
            if event.key() != key(row) {
                return Err(REFUSED);
            }
        }
        if let Some(previous) = self.stages.get(3) {
            if previous != &applied {
                return Err(REFUSED);
            }
            Ok(())
        } else {
            self.append(applied).await
        }
    }
}

pub(super) struct Replay<'a> {
    writer: &'a mut CpGapWriter,
    previous: BTreeMap<Uuid, EventKey>,
    state: &'a mut Locked,
    journal: Option<&'a super::Recheck>,
    locks: Option<&'a mut super::StepHold>,
}

impl GapSink for Replay<'_> {
    async fn restore_gap(
        &mut self,
        row: &GapCorrection,
        proof: &serde_json::Value,
    ) -> Result<Uuid, GapError> {
        self.state
            .before_helper(self.journal, self.locks.as_deref_mut())
            .await
            .map_err(|_| GapError::Evidence("restore_gap_guard_lost"))?;
        if self.previous.is_empty() {
            return self.writer.restore_gap(row, proof).await;
        }
        let id = self.writer.replay(row, proof).await?;
        if self.previous.remove(&id) != Some(key(row)) {
            return Err(GapError::Evidence("restore_gap_adjustment_mismatch"));
        }
        Ok(id)
    }
}
