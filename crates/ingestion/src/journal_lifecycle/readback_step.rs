//! The readback step of a round: SQL witness and native receipt of one phase,
//! recorded as one phase record; the standby waits for replay past the fence.
use super::actor::{self, Node};
use super::closure;
use super::events::LifecycleEvent;
use super::hooks::HookPoint;
use super::round::{Observed, RoundOutcome, STANDBY_UNCONFIRMED, YIELDS_TO_DUE, decode_hex};
use super::runner::{Lifecycle, LifecycleError};
use super::schedule;
use super::sql::{self, Append};
use super::timings::{LifecycleTimings, READBACK_FLOOR};
use super::witness::{self, SavedItem};
use crate::journal_pg::parse_lsn;
use crate::journal_readback::{ActorPhase, Fork, Receipt};
use chrono::{DateTime, Utc};
use std::time::Duration;
use uuid::Uuid;

impl Lifecycle {
    /// Q2: a silent standby leaves the round for a later pass, visibly.
    fn standby_retry(&mut self, code: &'static str) -> RoundOutcome {
        self.emit(LifecycleEvent::AdmissionLeftOpen { reason: code });
        RoundOutcome::Unfinished(code)
    }

    pub(super) async fn saved_items(
        &self,
        operation_id: Uuid,
        phase: ActorPhase,
    ) -> Result<Vec<SavedItem>, LifecycleError> {
        let rows = sql::export(&self.pools.primary, operation_id, phase.export_phase())
            .await
            .map_err(LifecycleError::sql("export"))?;
        rows.iter()
            .filter(|row| row.row_kind == "item")
            .map(|row| {
                Ok(SavedItem {
                    item_no: row.item_no.ok_or(LifecycleError::Export("item"))?,
                    main_segment_zero: row.fork.as_deref().and_then(Fork::parse)
                        == Some(Fork::Main)
                        && row.segment == Some(0),
                    size_bytes: row.size_bytes.ok_or(LifecycleError::Export("item"))?,
                })
            })
            .collect()
    }

    /// SQL witness + native receipt of one phase, recorded as one phase record.
    pub(super) async fn readback(
        &mut self,
        operation_id: Uuid,
        observed: &Observed,
        phase: ActorPhase,
    ) -> Result<Option<RoundOutcome>, LifecycleError> {
        let manifest = observed
            .manifest
            .as_ref()
            .ok_or(LifecycleError::Export("manifest"))?;
        let Some((deadlines, _)) = observed.view.captured else {
            return Err(LifecycleError::Export("manifest"));
        };
        let standby = phase == ActorPhase::Standby;
        if standby && let Some(waits) = self.standby_elsewhere().await {
            return Ok(Some(waits));
        }
        let saved = self.saved_items(operation_id, phase).await?;
        if standby {
            self.hooks.at(HookPoint::BeforeStandbyReadback).await;
            let fence = manifest.fence_lsn.as_deref().and_then(parse_lsn);
            if !self.wait_standby_replay(fence, deadlines.standby_end).await {
                self.incident(operation_id, observed, STANDBY_UNCONFIRMED)
                    .await?;
                return Ok(Some(RoundOutcome::Unfinished(STANDBY_UNCONFIRMED)));
            }
            let needed = self.timings.witness_timeout() + READBACK_FLOOR;
            if !self.step_fits_before_due(needed) {
                return Ok(Some(self.yield_to_due(operation_id)));
            }
        }
        let witness_pool = if standby {
            &self.pools.standby
        } else {
            &self.pools.primary
        };
        // A paused or unreachable node must not hang the round.
        let sql_verdict = match tokio::time::timeout(
            self.timings.witness_timeout(),
            sql::sql_witness(witness_pool, operation_id),
        )
        .await
        {
            Ok(Ok(rows)) => witness::classify(phase, &saved, &rows),
            _ => Err("sql_witness_unavailable"),
        };
        if standby && sql_verdict == Err("sql_witness_unavailable") {
            return Ok(Some(self.standby_retry("sql_witness_unavailable")));
        }
        let now = sql::clock(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("clock"))?;
        let end = if standby {
            deadlines.standby_end
        } else {
            deadlines.round_end
        };
        let budget = LifecycleTimings::actor_budget((end - now).to_std().unwrap_or(Duration::ZERO));
        if standby {
            self.hooks.at(HookPoint::BeforeStandbyActor).await;
            if !self.step_fits_before_due(budget) {
                return Ok(Some(self.yield_to_due(operation_id)));
            }
        }
        let (node, actor) = if standby {
            (Node::Standby, self.standby_actor.clone())
        } else {
            (Node::Primary, self.primary_actor.clone())
        };
        let receipt = match actor.run(node, operation_id, phase, budget).await {
            Ok(output) => actor::interpret(&output, operation_id, phase, &manifest.manifest_sha256),
            Err(code) => Err(code),
        };
        let receipt: Receipt = match receipt {
            Ok(receipt) => receipt,
            Err(code) if standby && closure::standby_retries(code) => {
                return Ok(Some(self.standby_retry(code)));
            }
            Err(code) => {
                self.incident(operation_id, observed, code).await?;
                return Ok(Some(if standby {
                    RoundOutcome::Unfinished(code)
                } else {
                    RoundOutcome::Incident(code)
                }));
            }
        };
        let passed = receipt.passed && sql_verdict.is_ok();
        let digest =
            decode_hex(&manifest.manifest_sha256).ok_or(LifecycleError::Export("digest"))?;
        let record = match phase {
            ActorPhase::PreDrop => "captured",
            ActorPhase::Primary => "primary_readback",
            ActorPhase::Standby | ActorPhase::Tombstone => "standby_readback",
        };
        let appended = sql::append(
            &self.pools.primary,
            Append {
                operation_id,
                manifest_sha256: &digest,
                phase: record,
                node_slot: receipt.binding.node_slot.as_str(),
                node_incarnation: receipt.node_incarnation,
                result: if passed { "pass" } else { "fail" },
                receipt: Some((receipt.receipt_id, receipt.receipt_sha256)),
                fence_lsn: None,
                replay_lsn: if standby {
                    receipt.replay_lsn.clone()
                } else {
                    None
                },
            },
        )
        .await;
        if let Err(error) = appended {
            self.emit(LifecycleEvent::StepFailed {
                step: "append_readback",
                sqlstate: sql::sqlstate(&error),
            });
            self.incident(operation_id, observed, "readback_not_recorded")
                .await?;
            return Ok(Some(RoundOutcome::Incident("readback_not_recorded")));
        }
        if !passed {
            let code = sql_verdict.err().unwrap_or("native_witness_failed");
            self.incident(operation_id, observed, code).await?;
            if phase == ActorPhase::PreDrop {
                return Ok(Some(RoundOutcome::Incident(code)));
            }
        }
        Ok(None)
    }

    /// A deferred confirmation was admitted on its expected length, but the
    /// primary queries between its steps have no client timeout: a primary
    /// that hung mid-confirmation and woke up must not start a long step that
    /// can no longer end before the nearest due pair, whose missed dispatch
    /// closes admission for good. Nothing is interrupted instead: a dropped
    /// primary query would be harmless, but a killed actor can leave a
    /// truncated create-once receipt. Only the local clock is read here.
    fn step_fits_before_due(&self, needed: Duration) -> bool {
        let left = self
            .yield_at
            .map(|at| at.saturating_duration_since(tokio::time::Instant::now()));
        schedule::step_fits(left, needed)
    }

    /// The round yields: no incident and no record, it keeps waiting for
    /// the standby. The runtime drops the pass report, so the yield is also
    /// an event; a yield ends the drive and the walk, so once per pass.
    fn yield_to_due(&mut self, operation_id: Uuid) -> RoundOutcome {
        self.emit(LifecycleEvent::RoundStep {
            operation_id,
            step: YIELDS_TO_DUE,
        });
        RoundOutcome::Unfinished(YIELDS_TO_DUE)
    }

    /// The standby slot's own worker runs its phase (4-07 S19b); here the
    /// round waits (Q2), as it does when the slot cannot be read.
    async fn standby_elsewhere(&mut self) -> Option<RoundOutcome> {
        match self.standby_actor.runs_here(Node::Standby).await {
            Ok(true) => None,
            Ok(false) => Some(self.standby_retry(closure::STANDBY_ON_PEER)),
            Err(code) => Some(self.standby_retry(code)),
        }
    }

    pub(super) async fn wait_standby_replay(
        &mut self,
        fence: Option<u64>,
        standby_end: DateTime<Utc>,
    ) -> bool {
        let Some(fence) = fence else {
            return false;
        };
        // Past standby_end the round already is an incident and only probes
        // once per pass; a frozen standby connection must not hold that pass
        // for a whole standby budget. An unreadable clock counts as late.
        let late = match sql::clock(&self.pools.primary).await {
            Ok(now) => now > standby_end,
            Err(_) => true,
        };
        let budget = if late {
            self.timings.replay_probe()
        } else {
            self.timings.standby
        };
        let started = tokio::time::Instant::now();
        loop {
            let left = budget
                .saturating_sub(started.elapsed())
                .max(Duration::from_millis(100));
            if let Ok(Ok(Some(replay))) =
                tokio::time::timeout(left, sql::replay_lsn(&self.pools.standby)).await
                && parse_lsn(&replay).is_some_and(|lsn| lsn >= fence)
            {
                return true;
            }
            let now = sql::clock(&self.pools.primary).await.unwrap_or(standby_end);
            if started.elapsed() >= budget || now > standby_end {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}
