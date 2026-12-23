//! One round of a due pair, driven step by step by the pure machine. Each
//! iteration re-observes the catalog and the append-only records, so a
//! restart, retry or unknown COMMIT continues from the same absolute deadlines.
use super::backoff;
use super::events::LifecycleEvent;
use super::hooks::HookPoint;
use super::machine::{self, LeafState, Recorded, Step, View};
use super::runner::{Catalog, Lifecycle, LifecycleError};
use super::schedule::{self, Deadlines};
use super::sql::{self, Append};
use crate::journal_readback::{ActorPhase, Bootstrap, Manifest};
use chrono::{DateTime, Duration as Span, Utc};
use std::time::Duration;
use uuid::Uuid;

/// Upper bound of machine iterations of one drive (each step is bounded).
const MAX_STEPS: usize = 128;

/// Outcome code (and incident reason) of a standby confirmation whose replay
/// did not reach the fence in time, or whose standby did not answer.
pub(super) const STANDBY_UNCONFIRMED: &str = "standby_unconfirmed";
/// Outcome code of a deferred confirmation that yielded to a nearer due pair:
/// no incident and no record, the round keeps waiting for the standby.
pub(super) const YIELDS_TO_DUE: &str = "yields_to_due";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoundOutcome {
    /// Both readbacks passed, no incident: `complete` recorded.
    Complete {
        round_ms: i64,
        standby_ms: i64,
    },
    /// An incident was recorded (or, before capture, reported); proofs kept.
    Incident(&'static str),
    /// `journal_meta.maint_paused_at`: nothing destructive was done.
    Paused,
    NotDue,
    /// Refused before capture (no manifest): event only, retried next tick.
    Refused(&'static str),
    /// The round stopped before a final record (e.g. standby unreachable).
    Unfinished(&'static str),
}

impl RoundOutcome {
    /// No further step will ever be taken for this operation.
    pub fn finished(&self) -> bool {
        matches!(self, Self::Complete { .. } | Self::Incident(_))
    }
}

pub(super) struct Observed {
    pub(super) view: View,
    pub(super) bootstrap: Bootstrap,
    pub(super) manifest: Option<Manifest>,
    pub(super) leaves: [Option<i64>; 2],
}

pub(super) fn micros(at_us: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_micros(at_us).unwrap_or(DateTime::<Utc>::MIN_UTC)
}

fn last_result(manifest: &Manifest, phase: &str, with_receipt: bool) -> Option<bool> {
    manifest
        .phases
        .iter()
        .rev()
        .find(|record| record.phase == phase && (!with_receipt || record.receipt_sha256.is_some()))
        .map(|record| record.result == "pass")
}

pub(super) fn recorded(manifest: &Manifest) -> Recorded {
    Recorded {
        pre_drop: last_result(manifest, "captured", true),
        drop_committed: manifest.has_phase("drop_committed", "pass"),
        primary: last_result(manifest, "primary_readback", false),
        standby: last_result(manifest, "standby_readback", false),
        incident: manifest.has_incident(),
        complete: manifest.has_phase("complete", "pass"),
    }
}

fn phase_at(manifest: &Manifest, phase: &str) -> Option<DateTime<Utc>> {
    manifest
        .phases
        .iter()
        .find(|record| record.phase == phase)
        .map(|record| micros(record.at_us))
}

pub(super) fn decode_hex(text: &str) -> Option<Vec<u8>> {
    text.len()
        .is_multiple_of(2)
        .then(|| {
            (0..text.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
                .collect()
        })
        .flatten()
}

impl Lifecycle {
    pub(super) fn deadlines(&self, manifest: &Manifest) -> Deadlines {
        Deadlines::new(
            micros(manifest.captured_at_us),
            [
                micros(manifest.event_key_deadline_us),
                micros(manifest.business_key_deadline_us),
            ],
            &self.timings,
        )
    }

    pub(super) async fn observe(
        &mut self,
        operation_id: Uuid,
        event_hour: DateTime<Utc>,
    ) -> Result<Observed, LifecycleError> {
        let meta = sql::meta(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("meta"))?;
        let rows = sql::export(&self.pools.primary, operation_id, "status")
            .await
            .map_err(LifecycleError::sql("export_status"))?;
        let header = |kind: &str| {
            rows.iter()
                .find(|row| row.row_kind == kind)
                .and_then(|row| row.header.clone())
        };
        let bootstrap = Bootstrap::from_header(
            &header("bootstrap").ok_or(LifecycleError::Export("bootstrap"))?,
        )
        .map_err(|_| LifecycleError::Export("bootstrap"))?;
        let manifest = match header("manifest") {
            Some(text) => {
                Some(Manifest::from_header(&text).map_err(|_| LifecycleError::Export("manifest"))?)
            }
            None => None,
        };
        let leaves = match &manifest {
            Some(manifest) => [
                Some(i64::from(manifest.event_key_leaf_oid)),
                Some(i64::from(manifest.business_key_leaf_oid)),
            ],
            None => {
                let catalog: Catalog = self.discover().await?;
                [
                    catalog
                        .leaf("dedup_event_key", event_hour)
                        .map(|leaf| leaf.oid),
                    catalog
                        .leaf("dedup_business_key", schedule::business_hour(event_hour))
                        .map(|leaf| leaf.oid),
                ]
            }
        };
        let known: Vec<i64> = leaves.iter().flatten().copied().collect();
        let states = sql::leaf_states(&self.pools.primary, &known)
            .await
            .map_err(LifecycleError::sql("leaf_states"))?;
        let state = |oid: Option<i64>| match oid
            .and_then(|oid| states.iter().find(|(o, _, _)| *o == oid))
        {
            None => LeafState::Gone,
            Some((_, false, _)) => LeafState::Detached,
            Some((_, true, true)) => LeafState::Pending,
            Some((_, true, false)) => LeafState::Attached,
        };
        let captured = manifest
            .as_ref()
            .map(|manifest| (self.deadlines(manifest), recorded(manifest)));
        let round_overrun = manifest.as_ref().is_some_and(|manifest| {
            phase_at(manifest, "primary_readback")
                .is_some_and(|at| at > self.deadlines(manifest).round_end)
        });
        let (due, privacy) = self.due_and_privacy(event_hour);
        Ok(Observed {
            view: View {
                now: meta.now,
                event_hour,
                due,
                privacy,
                paused: meta.paused,
                captured,
                leaves: [state(leaves[0]), state(leaves[1])],
                round_overrun,
            },
            bootstrap,
            manifest,
            leaves,
        })
    }

    /// Drives the round of the pair (event hour `t`, business hour `t-72h`).
    pub async fn drive(
        &mut self,
        event_hour: DateTime<Utc>,
    ) -> Result<RoundOutcome, LifecycleError> {
        self.ensure_leader().await?;
        let meta = sql::meta(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("meta"))?;
        let operation_id = schedule::operation_id(meta.dataset_id, event_hour);
        let mut attempts = 0usize;
        for _ in 0..MAX_STEPS {
            let mut observed = self.observe(operation_id, event_hour).await?;
            if observed.manifest.is_none() && !schedule::is_due(observed.view.now, event_hour) {
                return Ok(RoundOutcome::NotDue);
            }
            if observed.manifest.is_none()
                && observed.leaves[0].is_some()
                && observed.leaves[1].is_none()
            {
                if !self
                    .retro_partner(operation_id, event_hour, &observed)
                    .await?
                {
                    return Ok(RoundOutcome::Refused("partner_missing"));
                }
                continue;
            }
            if let Some(missed) = machine::missed(&observed.view, &self.timings) {
                self.incident(operation_id, &observed, missed.code())
                    .await?;
                if observed.manifest.is_some() {
                    observed = self.observe(operation_id, event_hour).await?;
                }
            }
            let step = machine::next(&observed.view, &self.timings);
            self.emit(LifecycleEvent::RoundStep {
                operation_id,
                step: step_code(step),
            });
            match step {
                Step::Capture => {
                    if let Some(outcome) = self
                        .capture(operation_id, event_hour, &observed, &mut attempts)
                        .await?
                    {
                        return Ok(outcome);
                    }
                }
                Step::Detach(leaf) | Step::Finalize(leaf) => {
                    self.detach(
                        operation_id,
                        &observed,
                        leaf,
                        matches!(step, Step::Finalize(_)),
                        &mut attempts,
                    )
                    .await?;
                }
                Step::PreDropCheck => {
                    if let Some(outcome) = self
                        .readback(operation_id, &observed, ActorPhase::PreDrop)
                        .await?
                    {
                        return Ok(outcome);
                    }
                }
                Step::Drop => {
                    if let Some(outcome) = self
                        .drop_pair(operation_id, &observed, &mut attempts)
                        .await?
                    {
                        return Ok(outcome);
                    }
                }
                Step::RecordDropCommitted => self.drop_committed(operation_id, &observed).await?,
                Step::PrimaryReadback => {
                    if let Some(outcome) = self
                        .readback(operation_id, &observed, ActorPhase::Primary)
                        .await?
                    {
                        return Ok(outcome);
                    }
                }
                Step::StandbyReadback => {
                    if let Some(outcome) = self
                        .readback(operation_id, &observed, ActorPhase::Standby)
                        .await?
                    {
                        return Ok(outcome);
                    }
                }
                Step::Complete => return self.complete(operation_id, &observed).await,
                Step::Done => {
                    return Ok(
                        if observed
                            .manifest
                            .as_ref()
                            .is_some_and(Manifest::has_incident)
                        {
                            RoundOutcome::Incident("recorded")
                        } else {
                            RoundOutcome::Unfinished("done")
                        },
                    );
                }
                Step::Paused => {
                    self.emit(LifecycleEvent::Paused { operation_id });
                    return Ok(RoundOutcome::Paused);
                }
                Step::Stop(stop) => {
                    self.incident(operation_id, &observed, stop.code()).await?;
                    return Ok(if observed.manifest.is_some() {
                        RoundOutcome::Incident(stop.code())
                    } else {
                        RoundOutcome::Refused(stop.code())
                    });
                }
            }
        }
        Ok(RoundOutcome::Unfinished("step_limit"))
    }

    /// The business partner of hour `t-72h` is missing: only a retro leaf
    /// of an hour before the trusted bootstrap hour, and only before capture.
    async fn retro_partner(
        &mut self,
        operation_id: Uuid,
        event_hour: DateTime<Utc>,
        observed: &Observed,
    ) -> Result<bool, LifecycleError> {
        let business = schedule::business_hour(event_hour);
        let bootstrap_hour = schedule::floor_hour(micros(observed.bootstrap.bootstrap_at_us));
        if business >= bootstrap_hour {
            self.incident(operation_id, observed, "partner_missing")
                .await?;
            return Ok(false);
        }
        sql::create_leaf(&self.pools.primary, "dedup_business_key", business)
            .await
            .map_err(LifecycleError::sql("create_retro_leaf"))?;
        self.emit(LifecycleEvent::LeafCreated {
            parent: "dedup_business_key",
            hour_us: business.timestamp_micros(),
        });
        Ok(true)
    }

    async fn pause_or_give_up(
        &mut self,
        attempts: &mut usize,
        deadline: DateTime<Utc>,
        salt: u64,
    ) -> Result<bool, LifecycleError> {
        let now = sql::clock(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("clock"))?;
        match backoff::next_pause(
            &self.timings,
            *attempts,
            now,
            Duration::from_millis(100),
            deadline,
            salt,
        ) {
            Some(pause) => {
                *attempts += 1;
                tokio::time::sleep(pause).await;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn capture(
        &mut self,
        operation_id: Uuid,
        event_hour: DateTime<Utc>,
        observed: &Observed,
        attempts: &mut usize,
    ) -> Result<Option<RoundOutcome>, LifecycleError> {
        let [Some(event_leaf), Some(business_leaf)] = observed.leaves else {
            return Ok(Some(RoundOutcome::Refused("leaves_missing")));
        };
        // Pre-capture retries never exceed the short budget from the first attempt.
        let deadline = observed.view.now.max(schedule::due(event_hour))
            + Span::from_std(self.timings.short).unwrap_or(Span::MAX);
        for leaf in [event_leaf, business_leaf] {
            if let Err(error) = sql::stage_leaf(&self.pools.primary, leaf).await {
                let state = sql::sqlstate(&error);
                if backoff::retryable(state.as_deref())
                    && self.pause_or_give_up(attempts, deadline, 1).await?
                {
                    return Ok(None);
                }
                self.incident(operation_id, observed, "stage_failed")
                    .await?;
                return Ok(Some(RoundOutcome::Refused("stage_failed")));
            }
        }
        match sql::capture(&self.pools.primary, operation_id, event_leaf, business_leaf).await {
            Ok(_) => Ok(None),
            Err(error) => {
                let state = sql::sqlstate(&error);
                let reason = match state.as_deref() {
                    Some("MR001") => {
                        self.emit(LifecycleEvent::DrainBlocked { operation_id });
                        if self.pause_or_give_up(attempts, deadline, 2).await? {
                            return Ok(None);
                        }
                        "drain_not_proven"
                    }
                    Some("MR002") => "drain_unknown",
                    Some("MR003") => return Ok(Some(RoundOutcome::NotDue)),
                    Some("MR004") => "leaf_shape",
                    Some("MR005") => "inventory_incomplete",
                    Some("MR006") => "manifest_conflict",
                    Some("MR007") => return Err(LifecycleError::NotLeader),
                    Some("MR010") => "runtime_audit",
                    Some("55P03" | "40P01")
                        if self.pause_or_give_up(attempts, deadline, 3).await? =>
                    {
                        return Ok(None);
                    }
                    _ => {
                        return Err(LifecycleError::Sql {
                            step: "capture",
                            sqlstate: state,
                        });
                    }
                };
                self.incident(operation_id, observed, reason).await?;
                Ok(Some(RoundOutcome::Refused(reason)))
            }
        }
    }

    async fn detach(
        &mut self,
        operation_id: Uuid,
        observed: &Observed,
        leaf: usize,
        finalize: bool,
        attempts: &mut usize,
    ) -> Result<(), LifecycleError> {
        let Some((deadlines, _)) = observed.view.captured else {
            return Err(LifecycleError::Export("manifest"));
        };
        let Some(timeout) = deadlines.detach_timeout(leaf, observed.view.now, &self.timings) else {
            return Ok(());
        };
        self.hooks.at(HookPoint::BeforeDetach(leaf)).await;
        let millis = u64::try_from(timeout.as_millis())
            .unwrap_or(u64::MAX)
            .max(1);
        if let Err(error) = sql::detach(&self.pools.detach, leaf, finalize, millis).await {
            let state = sql::sqlstate(&error);
            match state.as_deref() {
                // Interrupted wait (timeout, terminated or lost session): the
                // leaf is pending; FINALIZE resumes it in the same window.
                Some("57014" | "25P04" | "57P01" | "57P02" | "57P03") => {}
                Some(code) if code.starts_with("08") => {}
                Some("55P03" | "40P01") => {
                    if !self
                        .pause_or_give_up(attempts, deadlines.detach[leaf], 4)
                        .await?
                    {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
                // A server error is returned and reported once, by whoever
                // receives it; a driver error without a reply is only shown
                // here, and the catalog decides the next step.
                _ if error.as_database_error().is_some() => {
                    return Err(LifecycleError::Sql {
                        step: "detach",
                        sqlstate: state,
                    });
                }
                _ => self.emit(LifecycleEvent::StepFailed {
                    step: "detach",
                    sqlstate: state,
                }),
            }
        }
        let _ = operation_id;
        Ok(())
    }

    async fn drop_pair(
        &mut self,
        operation_id: Uuid,
        observed: &Observed,
        attempts: &mut usize,
    ) -> Result<Option<RoundOutcome>, LifecycleError> {
        let [Some(event_leaf), Some(business_leaf)] = observed.leaves else {
            return Err(LifecycleError::Export("leaves"));
        };
        let Some((deadlines, _)) = observed.view.captured else {
            return Err(LifecycleError::Export("manifest"));
        };
        self.hooks.at(HookPoint::BeforeDrop).await;
        let hooks = self.hooks.clone();
        let result = sql::drop_leaves(
            &self.pools.primary,
            operation_id,
            [event_leaf, business_leaf],
            || async move {
                hooks.at(HookPoint::BeforeDropCommit).await;
            },
        )
        .await;
        match result {
            Ok(()) => {
                self.hooks.at(HookPoint::AfterDropCommit).await;
                Ok(None)
            }
            Err(error) => {
                let state = sql::sqlstate(&error);
                match state.as_deref() {
                    Some("55P03" | "40P01") => {
                        if self
                            .pause_or_give_up(attempts, deadlines.round_end, 5)
                            .await?
                        {
                            return Ok(None);
                        }
                        // Retries never extend the round: the DROP is late, not early.
                        self.incident(operation_id, observed, "drop_retry_budget")
                            .await?;
                        Ok(Some(RoundOutcome::Incident("drop_retry_budget")))
                    }
                    Some("MR006") => {
                        self.incident(operation_id, observed, "identities_changed")
                            .await?;
                        Ok(Some(RoundOutcome::Incident("identities_changed")))
                    }
                    // No server reply: the COMMIT outcome is unknown; the catalog decides next.
                    None => Ok(None),
                    _ => Err(LifecycleError::Sql {
                        step: "drop",
                        sqlstate: state,
                    }),
                }
            }
        }
    }

    async fn drop_committed(
        &mut self,
        operation_id: Uuid,
        observed: &Observed,
    ) -> Result<(), LifecycleError> {
        let manifest = observed
            .manifest
            .as_ref()
            .ok_or(LifecycleError::Export("manifest"))?;
        // Post-COMMIT flush fence; after a restart or an unknown COMMIT the
        // post-recovery flush position (>= the COMMIT LSN).
        let fence = sql::flush_lsn(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("flush_lsn"))?;
        let digest =
            decode_hex(&manifest.manifest_sha256).ok_or(LifecycleError::Export("digest"))?;
        sql::append(
            &self.pools.primary,
            Append {
                operation_id,
                manifest_sha256: &digest,
                phase: "drop_committed",
                node_slot: &observed.bootstrap.active_slot,
                node_incarnation: observed.bootstrap.incarnation,
                result: "pass",
                receipt: None,
                fence_lsn: fence,
                replay_lsn: None,
            },
        )
        .await
        .map_err(LifecycleError::sql("append_drop_committed"))?;
        Ok(())
    }

    async fn complete(
        &mut self,
        operation_id: Uuid,
        observed: &Observed,
    ) -> Result<RoundOutcome, LifecycleError> {
        let manifest = observed
            .manifest
            .as_ref()
            .ok_or(LifecycleError::Export("manifest"))?;
        let digest =
            decode_hex(&manifest.manifest_sha256).ok_or(LifecycleError::Export("digest"))?;
        sql::append(
            &self.pools.primary,
            Append {
                operation_id,
                manifest_sha256: &digest,
                phase: "complete",
                node_slot: &observed.bootstrap.active_slot,
                node_incarnation: observed.bootstrap.incarnation,
                result: "pass",
                receipt: None,
                fence_lsn: None,
                replay_lsn: None,
            },
        )
        .await
        .map_err(LifecycleError::sql("append_complete"))?;
        let captured = micros(manifest.captured_at_us);
        let primary = phase_at(manifest, "primary_readback").unwrap_or(captured);
        let standby = phase_at(manifest, "standby_readback").unwrap_or(primary);
        let round_ms = (primary - captured).num_milliseconds();
        let standby_ms = (standby - primary).num_milliseconds();
        self.emit(LifecycleEvent::RoundComplete {
            operation_id,
            round_ms,
            standby_ms,
        });
        Ok(RoundOutcome::Complete {
            round_ms,
            standby_ms,
        })
    }
}

const fn step_code(step: Step) -> &'static str {
    match step {
        Step::Capture => "capture",
        Step::Detach(0) => "detach_event",
        Step::Detach(_) => "detach_business",
        Step::Finalize(0) => "finalize_event",
        Step::Finalize(_) => "finalize_business",
        Step::PreDropCheck => "pre_drop_check",
        Step::Drop => "drop",
        Step::RecordDropCommitted => "drop_committed",
        Step::PrimaryReadback => "primary_readback",
        Step::StandbyReadback => "standby_readback",
        Step::Complete => "complete",
        Step::Done => "done",
        Step::Paused => "paused",
        Step::Stop(_) => "stop",
    }
}
