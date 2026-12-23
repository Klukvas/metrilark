//! Independent checks for registered first-generation recovery. The
//! diagnostic returns no capability. Recording Before always performs a
//! new observation and a second guarded comparison after the actor exits.
use super::{
    CLOSED, Failover, FailoverError, Locked, REFUSED, RegisteredArchive, Stage, Uuid, archive,
    guard, origin::Ready,
};
use crate::{
    host::{
        cut_store::selection::wire::{ReadbackPin, RemoteRead},
        recovery::{Endpoint, before_archive, read_seal, reopen},
    },
    restore::{
        core::host_record::Slot,
        journal::{live, rollback::CursorLead},
    },
};
use metrilark_storage::backup_store::{ManifestHistory, ManifestSink};
use sqlx::PgPool;

#[derive(PartialEq, Eq)]
struct Source {
    pause: Uuid,
    ready: Ready,
    pin: ReadbackPin,
    previous: Option<Stage>,
}

impl Source {
    async fn read(cp: &Failover, id: Uuid) -> Result<(Self, Locked), FailoverError> {
        let mut locked = Box::pin(Locked::acquire(cp, id, false)).await?;
        let (ready, pin) = Box::pin(locked.registered_source()).await?;
        Ok((
            Self {
                previous: locked.stages.first().cloned(),
                pause: locked.pause,
                ready,
                pin,
            },
            locked,
        ))
    }

    async fn recheck(&self, cp: &Failover, id: Uuid) -> Result<Locked, FailoverError> {
        let (now, lock) = Box::pin(Self::read(cp, id)).await?;
        if &now != self {
            return Err(REFUSED);
        }
        Ok(lock)
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Action {
    Inspect,
    Before,
}

impl Failover {
    /// Compare the current registered installations with the audited
    /// unchanged first generation. Success is advisory for this read only.
    pub async fn check_registered_source(
        &self,
        id: Uuid,
        journal: &PgPool,
        sources: &RegisteredArchive<'_, impl ManifestHistory + ManifestSink>,
    ) -> Result<(), FailoverError> {
        Box::pin(self.registered_step(id, journal, sources, Action::Inspect)).await
    }

    /// Stop at the first durable receipt. No archive load or corrections.
    pub async fn record_registered_before(
        &self,
        id: Uuid,
        journal: &PgPool,
        sources: &RegisteredArchive<'_, impl ManifestHistory + ManifestSink>,
    ) -> Result<(), FailoverError> {
        Box::pin(self.registered_step(id, journal, sources, Action::Before)).await
    }

    async fn registered_step(
        &self,
        id: Uuid,
        journal: &PgPool,
        sources: &RegisteredArchive<'_, impl ManifestHistory + ManifestSink>,
        action: Action,
    ) -> Result<(), FailoverError> {
        let (source, locked) = Box::pin(Source::read(self, id)).await?;
        if action == Action::Inspect && source.previous.is_some() {
            return Err(REFUSED);
        }
        locked.tx.rollback().await?;
        let observation = &source.ready.observed;
        let key = observation.ledger.ok_or(REFUSED)?;
        let cut = observation.registered_cut.ok_or(REFUSED)?;
        let quiet = observation.quiet.ok_or(REFUSED)?;
        let cursor = observation.cursor;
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
        let mut leader = CursorLead::take(journal).await.map_err(|_| CLOSED)?;
        let mut held = live::hold(journal, cursor).await.map_err(|_| CLOSED)?;
        let flush = held.flush_lsn;
        let endpoint = Endpoint::Remote(sources.nodes, Slot::A);
        let result = Box::pin(held.monitor(&mut leader, async |witness, snapshot, check| {
            observation.check_journal(witness, snapshot)?;
            let probe = async || {
                check.confirm().await.map_err(|_| CLOSED)?;
                Box::pin(quiet.recheck(endpoint, id, source.pause, cursor, witness, flush))
                    .await
                    .map_err(|_| CLOSED)?;
                check.confirm().await.map_err(|_| CLOSED)
            };
            // The worker needs its own node lock. Read the certificate on
            // both sides of the comparison, never inside the paired locks.
            let certified = async || {
                check.confirm().await.map_err(|_| CLOSED)?;
                let seal = Box::pin(read_seal(
                    endpoint,
                    id,
                    source.pause,
                    cursor,
                    witness.volume,
                ))
                .await
                .map_err(|_| CLOSED)?;
                observation.check_certificate(&seal)?;
                check.confirm().await.map_err(|_| CLOSED)?;
                Ok::<_, FailoverError>(seal)
            };
            probe().await?;
            let seal = certified().await?;
            let frontier = seal.sealed_until;
            let plan = Box::pin(read.load_plan(sources.archive, frontier))
                .await
                .map_err(|_| CLOSED)?;
            archive::check_frontier(frontier, plan.as_ref())?;
            let planned = archive::planned(plan.as_ref())?;
            let op = super::live::gap_operation(id, cursor, &seal, snapshot)?.ok_or(REFUSED)?;
            let gap =
                super::remote::exposure_id(source.pause, &op, snapshot, planned, Some(witness))?;
            if planned != observation.archive || Some(gap) != observation.gap {
                return Err(REFUSED);
            }
            let locks = Box::pin(read.lock_comparison(id, source.pin, cut))
                .await
                .map_err(|_| CLOSED)?;
            Box::pin(guard::held(locks, Some(&check), async |_| {
                live::compare_current(journal, cursor, witness, snapshot)
                    .await
                    .map_err(|_| CLOSED)?;
                let mut state = Box::pin(source.recheck(self, id)).await?;
                if action == Action::Before {
                    Box::pin(state.confirm_registered_epoch()).await?;
                }
                Ok((state, ()))
            }))
            .await?;
            certified().await?;
            probe().await?;
            live::compare_current(journal, cursor, witness, snapshot)
                .await
                .map_err(|_| CLOSED)?;
            let current = Box::pin(source.recheck(self, id)).await?;
            check.confirm().await.map_err(|_| CLOSED)?;
            current.tx.rollback().await?;
            if read.binding(id).map_err(|_| CLOSED)? != key {
                return Err(CLOSED);
            }
            if action == Action::Inspect {
                return Ok::<_, FailoverError>(None);
            }
            // Never recapture an acknowledged or possibly committed Before.
            let frozen = match &source.previous {
                None => {
                    Box::pin(before_archive(
                        endpoint,
                        &op,
                        snapshot.clone(),
                        gap,
                        Some(witness.volume),
                    ))
                    .await
                }
                Some(Stage::Before {
                    source,
                    live: Some(saved),
                    ..
                }) if **saved == op => {
                    Box::pin(reopen(endpoint, &op, *source, Some(witness.volume))).await
                }
                _ => return Err(REFUSED),
            }
            .map_err(|_| CLOSED)?;
            if frozen.sealed_until() != frontier
                || frozen.source().id != gap
                || frozen.operation() != &op
            {
                return Err(REFUSED);
            }
            check.confirm().await.map_err(|_| CLOSED)?;
            Ok(Some((frozen, plan)))
        }))
        .await;
        held.release().await.map_err(|_| CLOSED)?;
        let Some((frozen, plan)) = result.map_err(|_| CLOSED)?? else {
            leader.release().await;
            return Ok(());
        };

        // Keep the worker key while switching to an independent snapshot.
        let mut second = live::hold(journal, cursor).await.map_err(|_| CLOSED)?;
        let flush = second.flush_lsn;
        let result = Box::pin(
            second.monitor(&mut leader, async |witness, snapshot, check| {
                observation.check_journal(witness, snapshot)?;
                if source.previous.is_none() && !frozen.confirms(snapshot) {
                    return Err(REFUSED);
                }
                let seal = Box::pin(read_seal(
                    endpoint,
                    id,
                    source.pause,
                    cursor,
                    witness.volume,
                ))
                .await
                .map_err(|_| CLOSED)?;
                observation.check_certificate(&seal)?;
                Box::pin(quiet.recheck(endpoint, id, source.pause, cursor, witness, flush))
                    .await
                    .map_err(|_| CLOSED)?;
                check.confirm().await.map_err(|_| CLOSED)?;
                let locks = Box::pin(read.lock_comparison(id, source.pin, cut))
                    .await
                    .map_err(|_| CLOSED)?;
                Box::pin(guard::held(locks, Some(&check), async |_| {
                    live::compare_current(journal, cursor, witness, snapshot)
                        .await
                        .map_err(|_| CLOSED)?;
                    let mut state = Box::pin(source.recheck(self, id)).await?;
                    Box::pin(state.confirm_registered_epoch()).await?;
                    if read.binding(id).map_err(|_| CLOSED)? != key {
                        return Err(CLOSED);
                    }
                    let (state, _) = Box::pin(self.stage_source(
                        state,
                        &frozen,
                        plan.as_ref(),
                        Some(witness.volume),
                        Some(source.ready.pin),
                    ))
                    .await?;
                    Ok((state, ()))
                }))
                .await
            }),
        )
        .await;
        second.release().await.map_err(|_| CLOSED)?;
        leader.release().await;
        result.map_err(|_| CLOSED)?
    }
}
