//! First-generation, unchanged journal only. Build the scope from the
//! original ordinary certificate and the first retained hour. Inspect
//! without mutation, then persist the operation before loading the archive.
use super::{
    ArchivePlan, CLOSED, Closed, CpArchiveLoader, CpGapWriter, Failover, FailoverError, GapOpening,
    GapStart, Locked, Operation, REFUSED, Stage, Uuid, archive, origin::Observation,
};
use crate::host::recovery::{self, Endpoint};
use crate::restore::{
    core::{adjudication::adjudicate, cut_file::Header, ordinary::ordinary_lower_bound},
    cp_failover::ledger_epoch,
    cp_restore::ledger::held::ordinary,
    journal::{exposure::ExposureSnapshot, live as journal_live, rollback::CursorLead},
};
use chrono::Duration;
use metrilark_ingestion::budget_sampler::seed::{
    Cursor, OrganizationScope, Origin, Position, Scope, SourceContext,
};
use metrilark_metering::restore_capture::RecoverySeal;
use sqlx::PgPool;

pub(super) fn match_binding(op: &Operation, live: Option<&Operation>) -> Result<(), FailoverError> {
    let unchanged = op.unchanged_journal().map_err(|_| REFUSED)?;
    if unchanged.then_some(op) != live {
        return Err(REFUSED);
    }
    Ok(())
}

impl Locked {
    pub(super) async fn check_cursor(&mut self, op: &Operation) -> Result<(), FailoverError> {
        let current = source_cursor(ledger_epoch::read_cursor_in(&mut self.tx).await?)?;
        if self.operation_id != op.operation_id || current != op.source.cp_cursor {
            return Err(REFUSED);
        }
        Ok(())
    }

    pub(super) async fn live_binding(
        &mut self,
        op: &Operation,
    ) -> Result<Option<Box<Operation>>, FailoverError> {
        if !op.unchanged_journal().map_err(|_| REFUSED)? {
            return Ok(None);
        }
        self.check_cursor(op).await?;
        Ok(Some(Box::new(op.clone())))
    }

    pub(super) async fn check_live_pin(&mut self) -> Result<(), FailoverError> {
        Box::pin(self.check_pin_at(false)).await
    }

    pub(super) async fn check_hours_pin(&mut self) -> Result<(), FailoverError> {
        if !matches!(
            self.stages.as_slice(),
            [
                Stage::Before {
                    live: Some(_),
                    window: Some(super::HeldWindow {
                        status: Some(_),
                        ..
                    }),
                    ..
                },
                Stage::Loaded { .. },
                Stage::Captured { .. },
                Stage::Applied { .. }
            ]
        ) {
            return Err(REFUSED);
        }
        Box::pin(self.check_pin_at(true)).await
    }

    async fn check_pin_at(&mut self, completed: bool) -> Result<(), FailoverError> {
        if matches!(self.stages.first(), Some(Stage::ReplayPending { .. })) {
            let pending = self.live_ready().await?.replay()?;
            if self.stages.as_slice() != [pending] {
                return Err(REFUSED);
            }
            archive::history(&mut self.tx, self.pause, None).await?;
            Box::pin(self.retained_record()).await?;
            return Ok(());
        }
        if let Some(Stage::Before {
            live: None,
            origin,
            window,
            ..
        }) = self.stages.first()
            && (origin.is_some() || window.is_some())
        {
            return Err(REFUSED);
        }
        if let Some(Stage::Before {
            live: Some(op),
            window,
            origin,
            source,
            ..
        }) = self.stages.first()
        {
            match_binding(op, Some(op))?;
            super::HeldWindow::check(op, *window).map_err(|_| REFUSED)?;
            let op = op.clone();
            let (origin, exposure) = (*origin, source.id);
            let ready = if completed {
                self.completed_origin(op.source.frozen_cut).await?
            } else {
                self.live_ready().await?
            };
            if Some(ready.pin) != origin
                || ready.observed.cursor != op.source.cp_cursor
                || ready.observed.gap != Some(exposure)
            {
                return Err(REFUSED);
            }
            self.live_volume = Some(ready.observed.volume);
            self.live_ledger = ready.observed.ledger;
            self.registered_cut = ready.observed.registered_cut;
            if let Some(Stage::Captured { receipt, .. }) = self.stages.get(2)
                && (receipt.envelope.binding != op.binding(super::ArtifactKind::SeedGapActuals)
                    || receipt.envelope.cursor != op.source.cp_cursor)
            {
                return Err(REFUSED);
            }
        }
        Ok(())
    }
}

pub(super) fn source_cursor(c: ledger_epoch::LedgerCursor) -> Result<Cursor, FailoverError> {
    let p = c.position.ok_or(REFUSED)?;
    let cursor = Cursor {
        origin: Origin {
            dataset_id: c.origin.dataset_id,
            activation_id: c.origin.activation_id,
            epoch: c.epoch,
        },
        position: Some(Position {
            txid: p.txid,
            seq: p.seq,
        }),
    };
    cursor.validate().map_err(|_| REFUSED)?;
    if c.epoch != 1 {
        return Err(REFUSED);
    }
    Ok(cursor)
}

/// A replay is a positive decision after the same origin, continuity and
/// full-suffix checks as a gap. Empty or unreadable inputs are errors.
pub(in crate::restore) fn gap_operation(
    id: Uuid,
    cursor: Cursor,
    seal: &RecoverySeal,
    journal: &ExposureSnapshot,
) -> Result<Option<Operation>, FailoverError> {
    let origin = cursor.origin;
    let oldest = journal.oldest.ok_or(REFUSED)?;
    let h0 = journal.h0_hour.ok_or(REFUSED)?;
    let cert = ordinary(seal);
    let bound = ordinary_lower_bound(Some(&cert), &[]).map_err(|_| REFUSED)?;
    let decision = adjudicate(Some(&journal.highwater), &cert, bound, &journal.suffix, &[])
        .map_err(|_| REFUSED)?;
    let cut = decision
        .suffix_cut
        .or(decision.covered_cut)
        .map(|p| Position {
            txid: p.txid,
            seq: p.seq,
        });
    if origin.epoch != 1
        || (origin.dataset_id, origin.activation_id, origin.epoch)
            != (seal.dataset_id, seal.activation_id, seal.epoch)
        || cursor.position.map(|p| (p.txid, p.seq)) != Some(seal.cursor)
        || seal.certificate_cursor > seal.cursor
        || seal.certificate_sha256 == [0; 32]
        || seal.snapshot_sha256 == [0; 32]
        || cursor.position.is_none()
        || cursor.position > cut
        || journal.frozen_cut.origin != origin
        || Some(oldest) > cut
        || cut != journal.frozen_cut.position
        || journal.h0_positions.is_none_or(|v| v == [0; 32])
    {
        return Err(REFUSED);
    }
    if cursor.position >= Some(oldest) {
        return Ok(None);
    }
    let end = h0.checked_add_signed(Duration::hours(1)).ok_or(REFUSED)?;
    if bound.ordinary_until >= end {
        return Err(REFUSED);
    }
    let op = Operation {
        operation_id: id,
        target: origin,
        scope: Scope {
            organization: OrganizationScope::All,
            from_hour: bound.ordinary_until,
            to_hour: end,
        },
        source: SourceContext {
            cp_cursor: cursor,
            frozen_cut: journal.frozen_cut,
            ordinary_certificate_id: seal.certificate_id,
            hourly_body: None,
            prior_input_body: None,
        },
    };
    journal.check_operation(&op).map_err(|_| REFUSED)?;
    Ok(Some(op))
}

#[derive(Clone, Copy)]
struct LiveChecks<'a> {
    header: Option<&'a Header>,
    quiet: Option<recovery::QuietPin>,
    journal: &'a PgPool,
    endpoint: Endpoint<'a>,
    id: Uuid,
    pause: Uuid,
    cursor: Cursor,
}

impl LiveChecks<'_> {
    async fn after_node(
        self,
        witness: &journal_live::Witness,
        snapshot: &ExposureSnapshot,
        check: &journal_live::Recheck,
    ) -> Result<recovery::QuietPair, Closed> {
        check.confirm().await.map_err(|_| Closed::Session)?;
        let pair = recovery::check_cut(
            self.endpoint,
            self.id,
            self.pause,
            self.cursor,
            witness,
            self.header,
        )
        .await?;
        if let Some(expected) = self.quiet
            && recovery::QuietPin::from_cut(self.header.ok_or(Closed::Provenance)?, pair)?
                != expected
        {
            return Err(Closed::Conflict);
        }
        journal_live::compare_current(self.journal, self.cursor, witness, snapshot)
            .await
            .map_err(|_| Closed::Conflict)?;
        check.confirm().await.map_err(|_| Closed::Session)?;
        Ok(pair)
    }
}

impl Failover {
    /// Resolve a live retry from the original audit entry. The current
    /// journal must still agree with its commitment. Never ask the worker
    /// for the original seal again once archive writes may have started.
    pub async fn recover_live_gap_on(
        &self,
        source: super::LiveRecovery<'_>,
        journal: &PgPool,
        endpoint: Endpoint<'_>,
        plan: Option<&ArchivePlan>,
        loader: &mut CpArchiveLoader,
        writer: &mut CpGapWriter,
    ) -> Result<Vec<Uuid>, FailoverError> {
        let id = source.request.operation_id;
        let cut = source.request.cut.cut();
        let stored = source.stored;
        let proof = stored.proof();
        let (pause, ready, existing) =
            Box::pin(super::step_transaction(&stored, endpoint, None, async {
                let mut state = Locked::acquire(self, id, false).await?;
                let pause = state.pause;
                let ready = state.authorize_source(source.request, &stored).await?;
                if proof.header.pause != pause
                    || (ready.observed.registered_cut.is_some() && ready.observed.quiet.is_none())
                    || ready.observed.gap.is_none()
                    || ready.observed.archive != archive::planned(plan)?
                {
                    return Err(REFUSED);
                }
                let existing = match state.stages.first() {
                    None => None,
                    Some(Stage::Before { live: Some(op), .. }) => Some(op.clone()),
                    _ => return Err(REFUSED),
                };
                Ok((state, (pause, ready, existing)))
            }))
            .await?;
        // Keep the worker key across both observations, including the
        // handoff from the first snapshot to the independent second one.
        let mut leader = CursorLead::take(journal).await.map_err(|_| CLOSED)?;
        let mut captured = None;
        let op = if let Some(op) = existing {
            *op
        } else {
            let (inspection, mut first, observed) = self
                .inspect_held(id, journal, endpoint, plan, &mut leader, Some(&stored))
                .await?;
            let LiveInspection::Gap(LivePreview { opening }) = inspection else {
                return Err(REFUSED);
            };
            if first.flush_lsn < proof.header.flush_lsn
                || opening.pause() != pause
                || ready.observed != observed
            {
                return Err(REFUSED);
            }
            let frozen = first
                .monitor(&mut leader, async |witness, _, _| {
                    if !witness.matches_body(proof, cut, id) {
                        return Err(REFUSED);
                    }
                    opening.freeze_on(endpoint).await
                })
                .await
                .map_err(|_| CLOSED)??;
            first.release().await.map_err(|_| CLOSED)?;
            captured = Some(frozen);
            opening.operation().clone()
        };
        // A second independent snapshot authenticates the frozen files.
        // On restart the only source of the expected commitment is the
        // first event in this pause. Keep the guard through the last ACK.
        let mut guard = journal_live::hold(journal, op.source.cp_cursor)
            .await
            .map_err(|_| CLOSED)?;
        if guard.flush_lsn < proof.header.flush_lsn {
            return Err(REFUSED);
        }
        let checks = LiveChecks {
            header: Some(proof.header),
            quiet: ready.observed.quiet,
            journal,
            endpoint,
            id,
            pause,
            cursor: op.source.cp_cursor,
        };
        // Keep the four independent monitored futures off the caller's
        // stack. Each includes its own peer sessions and CP transaction.
        let run = Box::pin(
            guard.monitor(&mut leader, async |witness, snapshot, check| {
                ready.observed.check_journal(witness, snapshot)?;
                if !witness.matches_body(proof, cut, id) {
                    return Err(REFUSED);
                }
                let selection = self
                    .select_bound(&op, Some(snapshot), plan, Some(witness))
                    .await?;
                checks
                    .after_node(witness, snapshot, &check)
                    .await
                    .map_err(|_| CLOSED)?;
                let run = match (selection, captured) {
                    (GapStart::Resume(run), None) if run.pause == pause => {
                        stored.confirm_choice().map_err(|_| CLOSED)?;
                        *run
                    }
                    (GapStart::Capture(checked), Some(frozen)) if checked.pause() == pause => {
                        Box::pin(super::step_transaction(
                            &stored,
                            endpoint,
                            Some(&check),
                            self.stage_bound(&checked, &frozen, plan, Some(ready.pin)),
                        ))
                        .await?
                    }
                    _ => return Err(REFUSED),
                };
                Ok(run)
            }),
        )
        .await
        .map_err(|_| CLOSED)??;
        // A node may reply after PG has closed the transaction, before
        // the next keepalive. Never hand such a reply to the CP writer.
        let op = &run.op;
        let volume = run.volume;
        let retained = &stored;
        Box::pin(
            guard.monitor(&mut leader, async |witness, snapshot, check| {
                let check = &check;
                run.load_checked(
                    plan,
                    loader,
                    Some(super::guard::Source {
                        stored: retained,
                        endpoint,
                        journal: Some(check),
                    }),
                    |source| async move {
                        let frozen = recovery::reopen(endpoint, op, source, volume).await?;
                        checks.after_node(witness, snapshot, check).await?;
                        retained.confirm_choice().map_err(|_| Closed::Provenance)?;
                        Ok(frozen)
                    },
                )
                .await
            }),
        )
        .await
        .map_err(|_| CLOSED)??;
        Box::pin(
            guard.monitor(&mut leader, async |witness, snapshot, check| {
                let check = &check;
                run.capture_checked(
                    Some(super::guard::Source {
                        stored: retained,
                        endpoint,
                        journal: Some(check),
                    }),
                    |source, archive, expected| async move {
                        let measured =
                            recovery::gap_actuals(endpoint, op, source, archive, expected, volume)
                                .await?;
                        checks.after_node(witness, snapshot, check).await?;
                        Ok(measured)
                    },
                )
                .await
            }),
        )
        .await
        .map_err(|_| CLOSED)??;
        let ids = Box::pin(
            guard.monitor(&mut leader, async |witness, snapshot, check| {
                let check = &check;
                run.apply_from(
                    writer,
                    Some(super::guard::Source {
                        stored: retained,
                        endpoint,
                        journal: Some(check),
                    }),
                    |source, archive, receipt, pin| async move {
                        let amendments =
                            recovery::prepare(endpoint, op, source, archive, receipt, pin, volume)
                                .await?;
                        checks.after_node(witness, snapshot, check).await?;
                        Ok(amendments)
                    },
                )
                .await
            }),
        )
        .await
        .map_err(|_| CLOSED)??;
        guard.release().await.map_err(|_| CLOSED)?;
        leader.release().await;
        Ok(ids)
    }

    async fn live_source(&self, id: Uuid) -> Result<(Uuid, Cursor), FailoverError> {
        let mut state = Locked::acquire(self, id, false).await?;
        if !matches!(state.stages.as_slice(), [] | [Stage::ReplayPending { .. }]) {
            return Err(REFUSED);
        }
        archive::history(&mut state.tx, state.pause, None).await?;
        let cursor = source_cursor(ledger_epoch::read_cursor_in(&mut state.tx).await?)?;
        state.tx.commit().await?;
        Ok((state.pause, cursor))
    }

    /// Probe before assigning any actor slot. A failure is never interpreted
    /// as a journal with no missing hours. The node reads its own ledger.
    pub async fn inspect_live_gap(
        &self,
        id: Uuid,
        journal: &PgPool,
        endpoint: Endpoint<'_>,
        plan: Option<&ArchivePlan>,
    ) -> Result<LivePreview, FailoverError> {
        match self.inspect_live(id, journal, endpoint, plan).await? {
            LiveInspection::Gap(preview) => Ok(preview),
            LiveInspection::Replay { .. } => Err(REFUSED),
        }
    }

    /// Advisory only. This never starts a replay, advances the cursor,
    /// loads an archive or gives permission to resume admission.
    pub async fn inspect_live(
        &self,
        id: Uuid,
        journal: &PgPool,
        endpoint: Endpoint<'_>,
        plan: Option<&ArchivePlan>,
    ) -> Result<LiveInspection, FailoverError> {
        let mut leader = CursorLead::take(journal).await.map_err(|_| CLOSED)?;
        let (inspection, guard, _) = self
            .inspect_held(id, journal, endpoint, plan, &mut leader, None)
            .await?;
        guard.release().await.map_err(|_| CLOSED)?;
        leader.release().await;
        Ok(inspection)
    }

    pub(super) async fn inspect_held(
        &self,
        id: Uuid,
        journal: &PgPool,
        endpoint: Endpoint<'_>,
        plan: Option<&ArchivePlan>,
        leader: &mut CursorLead,
        stored: Option<&crate::host::cut_store::Stored<'_>>,
    ) -> Result<(LiveInspection, journal_live::Hold, Observation), FailoverError> {
        let header = stored.map(|s| s.proof().header);
        let (pause, cursor) = self.live_source(id).await?;
        let mut guard = journal_live::hold(journal, cursor)
            .await
            .map_err(|_| CLOSED)?;
        let (opening, observed) = guard
            .monitor(leader, async |witness, snapshot, check| {
                let pair = recovery::check_cut(endpoint, id, pause, cursor, witness, header)
                    .await
                    .map_err(|_| CLOSED)?;
                let seal = recovery::read_seal(endpoint, id, pause, cursor, witness.volume)
                    .await
                    .map_err(|_| CLOSED)?;
                let confirmed = LiveChecks {
                    header,
                    quiet: None,
                    journal,
                    endpoint,
                    id,
                    pause,
                    cursor,
                }
                .after_node(witness, snapshot, &check)
                .await
                .map_err(|_| CLOSED)?;
                if confirmed != pair {
                    return Err(REFUSED);
                }
                archive::check_frontier(seal.sealed_until, plan)?;
                let gap = gap_operation(id, cursor, &seal, snapshot)?;
                let result = |inspection: LiveInspection| {
                    let mut observation =
                        Observation::read(cursor, &inspection, plan, &seal, witness, snapshot)?;
                    if let Some(stored) = stored {
                        observation.registered_cut = stored
                            .registered_ledger()
                            .map(|_| stored.manifest().sha256());
                        if observation.registered_cut.is_some() {
                            observation.quiet = Some(
                                recovery::QuietPin::from_cut(stored.proof().header, pair)
                                    .map_err(|_| REFUSED)?,
                            );
                        }
                        observation.ledger = stored
                            .check_plan(seal.sealed_until, plan, witness)
                            .map_err(|_| REFUSED)?;
                    }
                    Ok::<_, FailoverError>((inspection, observation))
                };
                if self.live_source(id).await? != (pause, cursor) {
                    return Err(REFUSED);
                }
                let Some(op) = gap else {
                    if plan.is_some() {
                        // Never silently ignore a requested archive.
                        return Err(REFUSED);
                    }
                    return result(LiveInspection::Replay {
                        from: cursor,
                        through: snapshot.frozen_cut,
                    });
                };
                let GapStart::Capture(opening) = self
                    .select_bound(&op, Some(snapshot), plan, Some(witness))
                    .await?
                else {
                    return Err(REFUSED);
                };
                if opening.pause() != pause {
                    return Err(REFUSED);
                }
                result(LiveInspection::Gap(LivePreview { opening }))
            })
            .await
            .map_err(|_| CLOSED)??;
        Ok((opening, guard, observed))
    }
}

/// An exact replay starts strictly after the restored ledger position.
#[derive(Debug)]
pub enum LiveInspection {
    Replay { from: Cursor, through: Cursor },
    Gap(LivePreview),
}

/// Read-only preview. It carries no authority to capture files or to
/// advance a checkpoint after the journal guard has been released.
#[derive(Debug)]
pub struct LivePreview {
    opening: Box<GapOpening>,
}

impl LivePreview {
    pub fn operation(&self) -> &Operation {
        self.opening.operation()
    }
    pub fn exposure_id(&self) -> Uuid {
        self.opening.exposure_id()
    }
}
