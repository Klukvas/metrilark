//! Independent step-9 pins in the restored audit log. Only the restore
//! path runs here. A new pause or a later step invalidates an old handle.
//! Rows contain identifiers and digests, never usage rows or paths.
use super::{Failover, FailoverError, Run, audit, steps};
use crate::host::{cut_store::selection::wire::StepHold, recovery::Frozen};
use crate::restore::cp_restore::ledger::held::{
    Amendments, BeforeArchive, CorrectionPin, GapPass, HeldWindow, PreparedGap, WorkerRequest,
};
use crate::restore::cp_restore::ledger::{
    archive_load::{ArchiveLoader, ArchivePlan, CpArchiveLoader},
    gap::CpGapWriter,
};
use crate::restore::journal::live::Recheck;
use metrilark_ingestion::budget_sampler::seed::{
    ArtifactKind, Closed, Operation, Receipt,
    sink_actor::{Expected, SeedStore, gap::ReceiptRef},
};
use serde::{Deserialize, Serialize};
use std::future::Future;
use tokio::net::UnixStream;
use uuid::Uuid;

#[path = "ledger_gap_archive.rs"]
mod archive;
#[path = "ledger_gap_hours.rs"]
mod hours;
pub(crate) use hours::HoursSource;
pub(super) use hours::audit_pair;
#[path = "ledger_gap_retained.rs"]
mod retained;
#[path = "ledger_gap_worker.rs"]
mod worker;
pub(super) use retained::Retained;
pub use worker::RegisteredArchive;
pub(super) use worker::WorkerAnchor;
#[path = "ledger_gap_live.rs"]
mod live;
pub(in crate::restore) use live::gap_operation;
pub use live::{LiveInspection, LivePreview};
#[path = "ledger_gap_origin.rs"]
mod origin;
pub use origin::{LiveRecovery, LiveStep};
#[path = "ledger_gap_source.rs"]
mod source;
pub use source::LiveCut;
#[path = "ledger_gap_load.rs"]
mod load;
#[path = "ledger_gap_preflight.rs"]
mod preflight;
#[path = "ledger_gap_progress.rs"]
mod progress;
pub use progress::GapStatus;
#[path = "ledger_gap_remote.rs"]
mod remote;
pub use remote::{GapOpening, GapStart};

const REFUSED: FailoverError = FailoverError("restore_gap_checkpoint_invalid");
const CLOSED: FailoverError = FailoverError("restore_gap_evidence_unavailable");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    operation_id: Uuid,
    pause: Uuid,
    stage: Stage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Stage {
    // Mutually exclusive with the archive/correction path. A recorded
    // interval is not evidence that the worker has processed it.
    ReplayPending {
        origin: [u8; 32],
        from: metrilark_ingestion::budget_sampler::seed::Cursor,
        through: metrilark_ingestion::budget_sampler::seed::Cursor,
    },
    Before {
        source: ReceiptRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<HeldWindow>,
        inventory: Option<ReceiptRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        live: Option<Box<Operation>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<[u8; 32]>,
    },
    Loaded {
        archive: Option<ReceiptRef>,
        inserted: i64,
        skipped: i64,
    },
    Captured {
        receipt: Box<Receipt>,
        corrections: CorrectionPin,
    },
    Applied {
        adjustments: u64,
        sha256: String,
    },
}

#[derive(Debug)]
struct Locked {
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    operation_id: Uuid,
    pause: Uuid,
    stages: Vec<Stage>,
    opened: Option<Uuid>,
    captured: Option<Uuid>,
    applied: Option<Uuid>,
    live_volume: Option<Uuid>,
    live_ledger: Option<[u8; 32]>,
    registered_cut: Option<[u8; 32]>,
    previous: std::collections::BTreeMap<Uuid, progress::EventKey>,
}

#[path = "ledger_gap_guard.rs"]
mod guard;
use guard::step_transaction;

impl Locked {
    async fn acquire(cp: &Failover, op: Uuid, loading: bool) -> Result<Self, FailoverError> {
        // The audit walk includes typed receipts and several SQL futures.
        // Do not embed its full frame at every acquisition site.
        Box::pin(Self::read_locked(cp, op, loading, false)).await
    }

    async fn read_locked(
        cp: &Failover,
        op: Uuid,
        loading: bool,
        hours: bool,
    ) -> Result<Self, FailoverError> {
        if cp.run != Run::Restore || op.is_nil() {
            return Err(REFUSED);
        }
        let mut tx = cp.pool.begin().await?;
        if !audit::serialize(&mut tx).await? {
            return Err(REFUSED);
        }
        for job in steps::RESTORE_PAUSES {
            if job == "all" && loading {
                let row=sqlx::query!("/*cp:restore_gap_load_lock*/ SELECT job FROM public.maintenance_pause WHERE job=$1 FOR NO KEY UPDATE",job).fetch_optional(&mut *tx).await?;
                if row.is_none() {
                    return Err(REFUSED);
                }
            } else if job != "reports" && !audit::lock_pause(&mut tx, job).await? {
                return Err(REFUSED);
            }
        }
        let barrier=sqlx::query!("/*cp:restore_gap_barrier*/ SELECT id,action,details FROM public.operator_event WHERE (action IN ('restore.run','failover.run') AND (action='failover.run' OR details->>'step' IN ('1','10','11','11a','12','13','14','15','16','done'))) OR (action IN ('maintenance.resume','maintenance.pause') AND details->>'job' IN ('all','reports','billing_write','billing_timers') AND details->>'changed' IS DISTINCT FROM 'false') ORDER BY id DESC LIMIT 1").fetch_optional(&mut *tx).await?.ok_or(REFUSED)?;
        if barrier.action != "restore.run"
            || barrier.details["step"] != "1"
            || !barrier.details["result"]["paused"].is_array()
        {
            return Err(REFUSED);
        }
        let pause = barrier.id;
        let rows=sqlx::query!("/*cp:restore_gap_progress*/ SELECT id,details FROM public.operator_event WHERE action='restore.run' AND details->>'step'='9' AND (id>$1 OR details->'result'->>'operation_id'=$2) ORDER BY id LIMIT 5",pause,op.to_string()).fetch_all(&mut *tx).await?;
        let opened = rows.first().map(|row| row.id);
        let captured = rows.get(2).map(|row| row.id);
        let applied = rows.get(3).map(|row| row.id);
        // Any helper call after the load receipt makes the worker snapshot
        // unsafe, even if an additional day happened to be skipped.
        if let Some(loaded) = rows.get(1) {
            archive::history(&mut tx, loaded.id, None).await?;
        }
        let mut stages = Vec::new();
        for row in rows {
            let item: Entry =
                serde_json::from_value(row.details["result"].clone()).map_err(|_| REFUSED)?;
            if row.id <= pause
                || item.pause != pause
                || item.operation_id != op
                || serde_json::json!({"step":"9","result":item}) != row.details
                || !matches!(
                    (stages.len(), &item.stage),
                    (0, Stage::Before { .. } | Stage::ReplayPending { .. })
                        | (1, Stage::Loaded { .. })
                        | (2, Stage::Captured { .. })
                        | (3, Stage::Applied { .. })
                )
            {
                return Err(REFUSED);
            }
            stages.push(item.stage);
        }
        let mut state = Self {
            tx,
            operation_id: op,
            pause,
            stages,
            opened,
            captured,
            applied,
            live_volume: None,
            live_ledger: None,
            registered_cut: None,
            previous: Default::default(),
        };
        if hours {
            Box::pin(state.check_hours_pin()).await?;
        } else {
            Box::pin(state.check_live_pin()).await?;
        }
        Box::pin(state.check_progress()).await?;
        Ok(state)
    }

    /// The helper commits on a different connection. Check both the
    /// journal and the original pause transaction before handing it work.
    async fn before_helper(
        &mut self,
        journal: Option<&Recheck>,
        locks: Option<&mut StepHold>,
    ) -> Result<(), FailoverError> {
        match (self.stages.first(), journal) {
            (Some(Stage::Before { live: Some(_), .. }), Some(check)) => {
                locks.ok_or(CLOSED)?.helper().await.map_err(|_| CLOSED)?;
                check.confirm().await.map_err(|_| CLOSED)?;
                self.check_live_pin().await
            }
            (Some(Stage::Before { live: None, .. }), None) => {
                if !audit::serialize(&mut self.tx).await? {
                    return Err(REFUSED);
                }
                Ok(())
            }
            _ => Err(REFUSED),
        }
    }

    async fn add(mut self, stage: Stage) -> Result<(), FailoverError> {
        self.append(stage).await?;
        self.tx.commit().await?;
        Ok(())
    }

    async fn append(&mut self, stage: Stage) -> Result<(), FailoverError> {
        let entry = Entry {
            operation_id: self.operation_id,
            pause: self.pause,
            stage,
        };
        audit::step_event(&mut self.tx, Run::Restore, "9", serde_json::json!(entry)).await?;
        Ok(())
    }
}

/// All actions for this handle must refer to the very same step-1 pause.
#[derive(Debug, Clone)]
pub struct GapRun {
    cp: Failover,
    op: Operation,
    volume: Option<Uuid>,
    pause: Uuid,
    source: ReceiptRef,
    window: Option<HeldWindow>,
    inventory: Option<ReceiptRef>,
}

impl Failover {
    /// Freeze both files and decision before writing the independent pin.
    /// No archive work is permitted until the pin has committed.
    pub async fn pin_gap(
        &self,
        store: &SeedStore,
        op: &Operation,
        pre: &BeforeArchive,
        plan: Option<&ArchivePlan>,
    ) -> Result<GapRun, FailoverError> {
        if op.unchanged_journal().map_err(|_| REFUSED)? {
            return Err(REFUSED);
        }
        let mut state = Locked::acquire(self, op.operation_id, false).await?;
        if state.stages.is_empty() {
            // The archive may have advanced while the source was frozen.
            // No helper event may fall between step 1 and this first pin.
            archive::history(&mut state.tx, state.pause, None).await?;
        }
        let source = pre.freeze(store).map_err(|_| CLOSED)?;
        let frozen = Frozen::local(store, op, source).map_err(|_| CLOSED)?;
        let (state, run) = self.stage_source(state, &frozen, plan, None, None).await?;
        state.tx.commit().await?;
        Ok(run)
    }

    async fn stage_source(
        &self,
        mut state: Locked,
        frozen: &Frozen,
        plan: Option<&ArchivePlan>,
        volume: Option<Uuid>,
        origin: Option<[u8; 32]>,
    ) -> Result<(Locked, GapRun), FailoverError> {
        let source = frozen.source();
        let pause = state.pause;
        let inventory = archive::inventory(source, frozen.sealed_until(), plan)?;
        let live = state.live_binding(frozen.operation()).await?;
        if live.is_some() != volume.is_some() || live.is_some() != origin.is_some() {
            return Err(REFUSED);
        }
        if let Some(pin) = origin {
            let ready = state.live_ready().await?;
            if ready.pin != pin
                || volume != Some(ready.observed.volume)
                || ready.observed.gap != Some(source.id)
                || ready.observed.archive != archive::planned(plan)?
            {
                return Err(REFUSED);
            }
        }
        let window = frozen.window;
        HeldWindow::check(frozen.operation(), window).map_err(|_| REFUSED)?;
        let stage = Stage::Before {
            source,
            window,
            inventory,
            live,
            origin,
        };
        if let Some(first) = state.stages.first() {
            if first != &stage {
                return Err(REFUSED);
            }
        } else {
            state.append(stage).await?;
        }
        Ok((
            state,
            GapRun {
                cp: self.clone(),
                op: frozen.operation().clone(),
                volume,
                pause,
                source,
                window,
                inventory,
            },
        ))
    }

    /// The caller can recover with only the operation, without consulting
    /// either post-archive DB for the initial snapshot.
    pub async fn resume_gap(
        &self,
        store: &SeedStore,
        op: &Operation,
    ) -> Result<GapRun, FailoverError> {
        self.resume_gap_with(op, |pin| std::future::ready(Frozen::local(store, op, pin)))
            .await
    }

    pub async fn resume_gap_with<F>(
        &self,
        op: &Operation,
        read: impl FnOnce(ReceiptRef) -> F,
    ) -> Result<GapRun, FailoverError>
    where
        F: Future<Output = Result<Frozen, Closed>>,
    {
        let state = Locked::acquire(self, op.operation_id, false).await?;
        let Some(&Stage::Before {
            source,
            window,
            inventory,
            ref live,
            ..
        }) = state.stages.first()
        else {
            return Err(REFUSED);
        };
        live::match_binding(op, live.as_deref())?;
        if live.is_some() {
            return Err(REFUSED);
        }
        let frozen = read(source).await.map_err(|_| CLOSED)?;
        if frozen.operation() != op || frozen.source() != source || frozen.window != window {
            return Err(REFUSED);
        }
        state.tx.commit().await?;
        Ok(GapRun {
            cp: self.clone(),
            op: op.clone(),
            volume: None,
            pause: state.pause,
            source,
            window,
            inventory,
        })
    }
}

impl GapRun {
    async fn lock(&self, loading: bool) -> Result<Locked, FailoverError> {
        let state = Locked::acquire(&self.cp, self.op.operation_id, loading).await?;
        let Some(Stage::Before {
            source,
            window,
            inventory,
            live,
            ..
        }) = state.stages.first()
        else {
            return Err(REFUSED);
        };
        live::match_binding(&self.op, live.as_deref())?;
        if state.live_volume != self.volume
            || state.pause != self.pause
            || *source != self.source
            || *inventory != self.inventory
            || *window != self.window
        {
            return Err(REFUSED);
        }
        Ok(state)
    }

    pub async fn load(
        &self,
        store: &SeedStore,
        plan: Option<&ArchivePlan>,
        loader: &mut CpArchiveLoader,
    ) -> Result<(), FailoverError> {
        self.load_with(plan, loader, |pin| {
            std::future::ready(Frozen::local(store, &self.op, pin))
        })
        .await
    }

    pub async fn load_with<F>(
        &self,
        plan: Option<&ArchivePlan>,
        loader: &mut CpArchiveLoader,
        read: impl FnOnce(ReceiptRef) -> F,
    ) -> Result<(), FailoverError>
    where
        F: Future<Output = Result<Frozen, Closed>>,
    {
        self.load_checked(plan, loader, None, read).await
    }

    async fn load_checked<F>(
        &self,
        plan: Option<&ArchivePlan>,
        loader: &mut CpArchiveLoader,
        scope: Option<guard::Source<'_>>,
        read: impl FnOnce(ReceiptRef) -> F,
    ) -> Result<(), FailoverError>
    where
        F: Future<Output = Result<Frozen, Closed>>,
    {
        let state = self.lock(true).await?;
        let frozen = read(self.source).await.map_err(|_| CLOSED)?;
        if frozen.operation() != &self.op
            || frozen.source() != self.source
            || frozen.window != self.window
            || archive::inventory(self.source, frozen.sealed_until(), plan)? != self.inventory
        {
            return Err(REFUSED);
        }
        let journal = scope.and_then(|scope| scope.journal);
        Box::pin(guard::protected(scope, async |locks| {
            Box::pin(self.load_locked(state, plan, loader, journal, locks)).await
        }))
        .await
    }

    async fn load_locked(
        &self,
        mut state: Locked,
        plan: Option<&ArchivePlan>,
        loader: &mut CpArchiveLoader,
        journal: Option<&Recheck>,
        mut locks: Option<&mut StepHold>,
    ) -> Result<(Locked, ()), FailoverError> {
        if state.stages.len() > 1 {
            self.check_loaded(&mut state, plan).await?;
            return Ok((state, ()));
        }
        let opened = state.opened.ok_or(REFUSED)?;
        let mut confirmed = archive::history(&mut state.tx, opened, plan).await?;
        // SQL writes its own per-day event in the same transaction. Resume
        // after that exact prefix even if the previous reply was lost.
        if let Some(plan) = plan {
            for day in &plan.days[confirmed.len()..] {
                state.before_helper(journal, locks.as_deref_mut()).await?;
                confirmed.push(
                    loader
                        .load(day)
                        .await
                        .map_err(|_| FailoverError("restore_archive_load_failed"))?,
                );
            }
        }
        // Wait for every helper which entered before the completion event.
        // Subsequent helpers see that event after the transaction releases.
        if !audit::lock_pause(&mut state.tx, "all").await? {
            return Err(REFUSED);
        }
        if archive::history(&mut state.tx, opened, plan).await? != confirmed {
            return Err(REFUSED);
        }
        let stage = archive::loaded(self.inventory, plan, &confirmed)?;
        state.before_helper(journal, locks).await?;
        state.append(stage).await?;
        Ok((state, ()))
    }

    async fn check_loaded(
        &self,
        state: &mut Locked,
        plan: Option<&ArchivePlan>,
    ) -> Result<(), FailoverError> {
        let opened = state.opened.ok_or(REFUSED)?;
        let confirmed = archive::history(&mut state.tx, opened, plan).await?;
        if state.stages.get(1) != Some(&archive::loaded(self.inventory, plan, &confirmed)?) {
            return Err(REFUSED);
        }
        self.archive(state)?;
        Ok(())
    }

    fn archive(&self, state: &Locked) -> Result<Option<ReceiptRef>, FailoverError> {
        let Some(&Stage::Loaded {
            archive,
            inserted,
            skipped,
        }) = state.stages.get(1)
        else {
            return Err(REFUSED);
        };
        if archive::receipt(self.inventory, inserted, skipped)? != archive {
            return Err(REFUSED);
        }
        Ok(archive)
    }

    fn pass(&self, store: &SeedStore, state: &Locked) -> Result<GapPass, FailoverError> {
        let archive = self.archive(state)?;
        let (pre, _) = BeforeArchive::resume(store, &self.op, self.source).map_err(|_| CLOSED)?;
        pre.after_archive(store, self.source, archive)
            .map_err(|_| CLOSED)
    }

    pub async fn capture<F>(
        &self,
        store: &SeedStore,
        launch: impl FnOnce(WorkerRequest) -> F,
    ) -> Result<(), FailoverError>
    where
        F: Future<
            Output = Result<
                (Expected, UnixStream),
                metrilark_ingestion::budget_sampler::seed::Closed,
            >,
        >,
    {
        let state = self.lock(false).await?;
        let pass = self.pass(store, &state)?;
        if let Some(Stage::Captured {
            receipt,
            corrections,
        }) = state.stages.get(2)
        {
            if pass.verify_capture(store, receipt).map_err(|_| CLOSED)? != *corrections {
                return Err(REFUSED);
            }
            state.tx.commit().await?;
            return Ok(());
        }
        let receipt = pass.capture(store, launch).await.map_err(|_| CLOSED)?;
        let corrections = pass.verify_capture(store, &receipt).map_err(|_| CLOSED)?;
        state
            .add(Stage::Captured {
                receipt: Box::new(receipt),
                corrections,
            })
            .await
    }

    /// The worker's pin commits independently before the first correction.
    /// Keep the release lock while replaying the idempotent CP helper.
    pub async fn apply(
        &self,
        store: &SeedStore,
        writer: &mut CpGapWriter,
    ) -> Result<Vec<Uuid>, FailoverError> {
        self.apply_with(writer, |source, archive, receipt| {
            std::future::ready(Amendments::reopen(
                store, &self.op, source, archive, &receipt,
            ))
        })
        .await
    }

    pub async fn apply_with<F>(
        &self,
        writer: &mut CpGapWriter,
        read: impl FnOnce(ReceiptRef, Option<ReceiptRef>, Receipt) -> F,
    ) -> Result<Vec<Uuid>, FailoverError>
    where
        F: Future<Output = Result<Amendments, Closed>>,
    {
        self.apply_from(writer, None, |source, archive, receipt, _| {
            read(source, archive, receipt)
        })
        .await
    }

    async fn apply_from<F>(
        &self,
        writer: &mut CpGapWriter,
        scope: Option<guard::Source<'_>>,
        read: impl FnOnce(ReceiptRef, Option<ReceiptRef>, Receipt, CorrectionPin) -> F,
    ) -> Result<Vec<Uuid>, FailoverError>
    where
        F: Future<Output = Result<Amendments, Closed>>,
    {
        let state = self.lock(true).await?;
        let batch = Box::pin(self.prepare_batch(&state, read)).await?;
        let journal = scope.and_then(|scope| scope.journal);
        Box::pin(guard::protected(scope, async |locks| {
            Box::pin(state.apply_batch(writer, batch, journal, locks)).await
        }))
        .await
    }

    async fn prepare_batch<F>(
        &self,
        state: &Locked,
        read: impl FnOnce(ReceiptRef, Option<ReceiptRef>, Receipt, CorrectionPin) -> F,
    ) -> Result<PreparedGap, FailoverError>
    where
        F: Future<Output = Result<Amendments, Closed>>,
    {
        let archive = self.archive(state)?;
        let Some(Stage::Captured {
            receipt,
            corrections,
        }) = state.stages.get(2)
        else {
            return Err(REFUSED);
        };
        read(self.source, archive, receipt.as_ref().clone(), *corrections)
            .await
            .map_err(|_| CLOSED)?
            .verify(&self.op, self.source, archive, receipt, *corrections)
            .map_err(|_| REFUSED)
    }
}

impl Locked {
    async fn apply_batch(
        mut self,
        writer: &mut CpGapWriter,
        batch: PreparedGap,
        journal: Option<&Recheck>,
        mut locks: Option<&mut StepHold>,
    ) -> Result<(Self, Vec<Uuid>), FailoverError> {
        let mut checked = self.replay(writer, batch.rows(), journal, locks.as_deref_mut())?;
        let ids = batch
            .dispatch(&mut checked)
            .await
            .map_err(|_| FailoverError("restore_gap_apply_failed"))?;
        self.before_helper(journal, locks).await?;
        self.confirm_adjustments(&ids, batch.rows()).await?;
        Ok((self, ids))
    }
}
