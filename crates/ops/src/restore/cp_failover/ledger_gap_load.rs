//! Resume from the committed Before receipt on registered test nodes.
//! The actor reopens the original files. No fresh capture or live seal
//! can substitute for the original archive frontier.
use super::{
    CLOSED, CorrectionPin, CpArchiveLoader, CpGapWriter, Failover, FailoverError, GapRun, Locked,
    PreparedGap, REFUSED, Receipt, RegisteredArchive, Stage, Uuid, archive, guard, remote,
};
use crate::{
    host::{
        cut_store::selection::wire::RemoteRead,
        recovery::{self, Endpoint},
    },
    restore::{
        core::host_record::Slot,
        journal::{live, rollback::CursorLead},
    },
};
use metrilark_storage::backup_store::{ManifestHistory, ManifestSink};
use sqlx::PgPool;

#[derive(Clone, Copy)]
enum Action<'a> {
    Load(&'a PgPool),
    Capture,
    Apply(&'a PgPool),
}

enum Work<'a> {
    Load(&'a PgPool),
    Capture(Box<(Receipt, CorrectionPin)>),
    Apply(&'a PgPool, Box<PreparedGap>),
}

impl Action<'_> {
    fn accepts(self, stages: &[Stage]) -> bool {
        match self {
            Self::Load(_) => matches!(
                stages,
                [Stage::Before { .. }] | [Stage::Before { .. }, Stage::Loaded { .. }]
            ),
            Self::Apply(_) => matches!(
                stages,
                [
                    Stage::Before { .. },
                    Stage::Loaded { .. },
                    Stage::Captured { .. }
                ] | [
                    Stage::Before { .. },
                    Stage::Loaded { .. },
                    Stage::Captured { .. },
                    Stage::Applied { .. }
                ]
            ),
            Self::Capture => matches!(
                stages,
                [Stage::Before { .. }, Stage::Loaded { .. }]
                    | [
                        Stage::Before { .. },
                        Stage::Loaded { .. },
                        Stage::Captured { .. }
                    ]
            ),
        }
    }
}

impl Failover {
    /// The archive writer must address the same control database as the
    /// audit reader, using its own fixed login and a separate connection.
    pub async fn load_registered_archive(
        &self,
        id: Uuid,
        journal: &PgPool,
        sources: &RegisteredArchive<'_, impl ManifestHistory + ManifestSink>,
        writer: &PgPool,
    ) -> Result<(), FailoverError> {
        Box::pin(self.resume_registered(id, journal, sources, Action::Load(writer))).await
    }

    /// Replay the committed prefix and apply only the remaining corrections.
    pub async fn apply_registered_archive(
        &self,
        id: Uuid,
        journal: &PgPool,
        sources: &RegisteredArchive<'_, impl ManifestHistory + ManifestSink>,
        writer: &PgPool,
    ) -> Result<(), FailoverError> {
        Box::pin(self.resume_registered(id, journal, sources, Action::Apply(writer))).await
    }

    fn check_writer(&self, writer: &PgPool) -> Result<(), FailoverError> {
        let control = self.pool.connect_options();
        let target = writer.connect_options();
        if target.get_username() != "cp_restore"
            || target.get_database().is_none()
            || control.get_database() != target.get_database()
            || control.get_host() != target.get_host()
            || control.get_socket() != target.get_socket()
            || control.get_port() != target.get_port()
        {
            return Err(REFUSED);
        }
        Ok(())
    }

    /// Pin the measured corrections only. No writer pool is available.
    pub async fn capture_registered_archive(
        &self,
        id: Uuid,
        journal: &PgPool,
        sources: &RegisteredArchive<'_, impl ManifestHistory + ManifestSink>,
    ) -> Result<(), FailoverError> {
        Box::pin(self.resume_registered(id, journal, sources, Action::Capture)).await
    }

    async fn resume_registered(
        &self,
        id: Uuid,
        journal: &PgPool,
        sources: &RegisteredArchive<'_, impl ManifestHistory + ManifestSink>,
        action: Action<'_>,
    ) -> Result<(), FailoverError> {
        if self.pool.connect_options().get_username() != "cp_failover" {
            return Err(REFUSED);
        }
        if let Action::Load(writer) | Action::Apply(writer) = action {
            self.check_writer(writer)?;
        }
        let mut state = Box::pin(Locked::acquire(self, id, false)).await?;
        let (ready, pin) = Box::pin(state.registered_ready()).await?;
        let [
            Stage::Before {
                source,
                window,
                inventory,
                live: Some(op),
                ..
            },
            ..,
        ] = state.stages.as_slice()
        else {
            return Err(REFUSED);
        };
        if !action.accepts(&state.stages) {
            return Err(REFUSED);
        }
        let opened = state.opened.ok_or(REFUSED)?;
        let observed = &ready.observed;
        let run = GapRun {
            cp: self.clone(),
            op: (**op).clone(),
            volume: Some(observed.volume),
            pause: state.pause,
            source: *source,
            window: *window,
            inventory: *inventory,
        };
        state.tx.rollback().await?;
        let key = observed.ledger.ok_or(REFUSED)?;
        let cut = observed.registered_cut.ok_or(REFUSED)?;
        let quiet = observed.quiet.ok_or(REFUSED)?;
        let cursor = observed.cursor;
        let read = Box::pin(RemoteRead::open(
            sources.nodes,
            id,
            Some(key),
            sources.evidence,
            sources.versions,
            sources.archive,
        ))
        .await
        .map_err(|_| CLOSED)?;
        let endpoint = Endpoint::Remote(sources.nodes, Slot::A);
        let mut leader = CursorLead::take(journal).await.map_err(|_| CLOSED)?;
        let mut held = live::hold(journal, cursor).await.map_err(|_| CLOSED)?;
        let flush = held.flush_lsn;
        let result = Box::pin(held.monitor(&mut leader, async |witness, snapshot, check| {
            observed.check_journal(witness, snapshot)?;
            let probe = async || {
                check.confirm().await.map_err(|_| CLOSED)?;
                Box::pin(quiet.recheck(endpoint, id, run.pause, cursor, witness, flush))
                    .await
                    .map_err(|_| CLOSED)?;
                check.confirm().await.map_err(|_| CLOSED)
            };
            probe().await?;
            let frozen = Box::pin(recovery::reopen(endpoint, &run.op, run.source, run.volume))
                .await
                .map_err(|_| CLOSED)?;
            if frozen.operation() != &run.op
                || frozen.source() != run.source
                || frozen.window != run.window
            {
                return Err(REFUSED);
            }
            let frontier = frozen.sealed_until();
            let plan = Box::pin(read.load_plan(sources.archive, frontier))
                .await
                .map_err(|_| CLOSED)?;
            let plan = plan.as_ref();
            let planned = archive::planned(plan)?;
            if planned != observed.archive
                || archive::inventory(run.source, frontier, plan)? != run.inventory
                || remote::exposure_id(run.pause, &run.op, snapshot, planned, Some(witness))?
                    != run.source.id
            {
                return Err(REFUSED);
            }
            probe().await?;
            let mut state = Box::pin(run.lock(!matches!(action, Action::Capture))).await?;
            if state.opened != Some(opened)
                || !action.accepts(&state.stages)
                || state.registered_ready().await? != (ready.clone(), pin)
            {
                return Err(REFUSED);
            }
            // Keep the pause and helper barrier across the worker call, but
            // acquire the paired file locks only after it releases the node.
            if !matches!(action, Action::Load(_)) {
                Box::pin(state.confirm_registered_epoch()).await?;
                Box::pin(run.check_loaded(&mut state, plan)).await?;
                check.confirm().await.map_err(|_| CLOSED)?;
            }
            let work = match action {
                Action::Load(writer) => Work::Load(writer),
                Action::Capture => {
                    let result = Box::pin(run.measure(&state, |source, archive, expected| {
                        recovery::gap_actuals(
                            endpoint, &run.op, source, archive, expected, run.volume,
                        )
                    }))
                    .await?;
                    probe().await?;
                    Work::Capture(Box::new(result))
                }
                Action::Apply(writer) => {
                    let batch =
                        Box::pin(run.prepare_batch(&state, |source, archive, receipt, pin| {
                            recovery::prepare(
                                endpoint, &run.op, source, archive, receipt, pin, run.volume,
                            )
                        }))
                        .await?;
                    probe().await?;
                    Work::Apply(writer, Box::new(batch))
                }
            };
            let locks = Box::pin(read.lock_comparison(id, pin, cut))
                .await
                .map_err(|_| CLOSED)?;
            Box::pin(guard::held(locks, Some(&check), async |locks| {
                live::compare_current(journal, cursor, witness, snapshot)
                    .await
                    .map_err(|_| CLOSED)?;
                Box::pin(state.confirm_registered_epoch()).await?;
                if read.binding(id).map_err(|_| CLOSED)? != key {
                    return Err(CLOSED);
                }
                match work {
                    Work::Load(writer) => {
                        let mut loader = CpArchiveLoader::new(writer.clone());
                        Box::pin(run.load_locked(state, plan, &mut loader, Some(&check), locks))
                            .await
                    }
                    Work::Capture(measured) => {
                        Box::pin(run.check_loaded(&mut state, plan)).await?;
                        Box::pin(run.record_capture(state, *measured)).await
                    }
                    Work::Apply(writer, batch) => {
                        Box::pin(run.check_loaded(&mut state, plan)).await?;
                        let mut writer = CpGapWriter::new(writer.clone());
                        let (state, _) =
                            Box::pin(state.apply_batch(&mut writer, *batch, Some(&check), locks))
                                .await?;
                        Ok((state, ()))
                    }
                }
            }))
            .await
        }))
        .await;
        held.release().await.map_err(|_| CLOSED)?;
        leader.release().await;
        result.map_err(|_| CLOSED)?
    }
}
