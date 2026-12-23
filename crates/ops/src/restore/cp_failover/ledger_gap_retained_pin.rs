//! Write the step-9 retained receipt for the live drills. Every entry
//! point is `pub` only for the drills and has no environment gate of its
//! own, so the whole module exists only in a `test-hooks` build.
use super::super::super::transition;
use super::super::{
    Failover, FailoverError, Locked, Operation, Run, SeedStore, audit, origin::Ready,
};
use super::{CLOSED, SourceBounds};
use crate::fencing::node::SshNodes;
use crate::host::recovery::{RegisteredRetained, RemoteAudit};
use crate::restore::journal::{live, rollback::CursorLead};
use crate::restore::services;
use chrono::Duration;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

impl SourceBounds {
    fn of(op: &Operation) -> Self {
        Self {
            certificate: op.source.ordinary_certificate_id,
            from_hour: op.scope.from_hour,
        }
    }
}

impl Locked {
    async fn save_retained(
        &mut self,
        op: &Operation,
        digest: [u8; 32],
    ) -> Result<(), FailoverError> {
        let current = self.retained_record().await?;
        let receipt = current.receipt(digest, Some(SourceBounds::of(op)))?;
        if let Some((_, original)) = &current.marker {
            return if *original == receipt {
                Ok(())
            } else {
                Err(CLOSED)
            };
        }
        audit::step_event(&mut self.tx, Run::Restore, "9.retained", json!(receipt)).await?;
        let saved = Box::pin(transition::retained_tail(&mut self.tx)).await?;
        if saved.event != current.event
            || saved.entry != current.entry
            || saved.marker.as_ref().map(|(_, r)| r) != Some(&receipt)
        {
            return Err(CLOSED);
        }
        Ok(())
    }
}

enum Source<'a> {
    Local(&'a SeedStore),
    Actor(&'a mut services::RetainedActor),
    Registered(&'a mut Option<Box<RegisteredRetained<'static>>>),
    Remote(&'a SshNodes, Option<Box<RemoteAudit>>),
}

impl Source<'_> {
    async fn read(
        &mut self,
        op: &Operation,
        journal: &crate::restore::journal::exposure::ExposureSnapshot,
        pause: Uuid,
        final_read: bool,
        ready: &Ready,
    ) -> Result<[u8; 32], FailoverError> {
        let (digest, seal) = match self {
            Self::Local(store) => {
                let verified =
                    services::retained_pin(store, op, journal, pause).map_err(|_| CLOSED)?;
                (verified.pin, verified.seal)
            }
            Self::Remote(nodes, session) => {
                if !final_read && session.is_none() {
                    *session = Some(Box::new(
                        Box::pin(RemoteAudit::begin(
                            nodes,
                            op,
                            ready.observed.volume,
                            journal,
                            pause,
                        ))
                        .await
                        .map_err(|_| CLOSED)?,
                    ));
                }
                Box::pin(session.as_mut().ok_or(CLOSED)?.read(final_read))
                    .await
                    .map_err(|_| CLOSED)?
            }
            Self::Registered(host) => {
                if !final_read && host.is_none() {
                    **host = Some(Box::new(
                        Box::pin(RegisteredRetained::start(op, ready.observed.volume))
                            .await
                            .map_err(|_| CLOSED)?,
                    ));
                }
                let host = host.as_mut().ok_or(CLOSED)?;
                host.check().map_err(|_| CLOSED)?;
                Box::pin(host.actor.read(op, journal, pause, final_read))
                    .await
                    .map_err(|_| CLOSED)?
            }
            Self::Actor(actor) => Box::pin(actor.read(op, journal, pause, final_read))
                .await
                .map_err(|_| CLOSED)?,
        };
        ready.observed.check_certificate(&seal)?;
        if seal.certificate_id != op.source.ordinary_certificate_id
            || seal.ordinary_until != op.scope.from_hour
            || journal
                .h0_hour
                .and_then(|h| h.checked_add_signed(Duration::hours(1)))
                != Some(op.scope.to_hour)
        {
            return Err(CLOSED);
        }
        Ok(digest)
    }
}

impl Failover {
    /// Compute the pin from existing certified slots, never an operator
    /// value. A lost commit response may only confirm an identical row.
    #[doc(hidden)]
    pub async fn pin_retained_source(
        &self,
        store: &SeedStore,
        op: &Operation,
        journal: &PgPool,
    ) -> Result<(), FailoverError> {
        Box::pin(self.pin_source(Source::Local(store), op, journal)).await
    }

    /// Keep private files with their owner. Only a supervised actor can
    /// return the two matching reads required for this transaction.
    #[doc(hidden)]
    pub async fn pin_retained_actor(
        &self,
        mut actor: services::RetainedActor,
        op: &Operation,
        journal: &PgPool,
    ) -> Result<(), FailoverError> {
        let result = Box::pin(self.pin_source(Source::Actor(&mut actor), op, journal)).await;
        actor.close().await;
        result
    }

    /// The audited journal fixes the expected volume. All executable and
    /// account choices belong to the node.
    #[doc(hidden)]
    pub async fn pin_registered_retained(
        &self,
        op: &Operation,
        journal: &PgPool,
    ) -> Result<(), FailoverError> {
        let mut host = None;
        let result = Box::pin(self.pin_source(Source::Registered(&mut host), op, journal)).await;
        if let Some(mut host) = host {
            host.actor.close().await;
        }
        result
    }

    /// The node channel. The transaction cannot commit until both reads
    /// agree and the registered command exits successfully.
    #[doc(hidden)]
    pub async fn pin_remote_retained(
        &self,
        nodes: &SshNodes,
        op: &Operation,
        journal: &PgPool,
    ) -> Result<(), FailoverError> {
        Box::pin(self.pin_source(Source::Remote(nodes, None), op, journal)).await
    }

    async fn pin_source(
        &self,
        source: Source<'_>,
        op: &Operation,
        journal: &PgPool,
    ) -> Result<(), FailoverError> {
        if journal.options().get_max_connections() < 2 {
            return Err(CLOSED);
        }
        let mut lead = CursorLead::take(journal).await.map_err(|_| CLOSED)?;
        let result = Box::pin(self.pin_held(source, op, journal, &mut lead)).await;
        lead.release().await;
        result
    }

    async fn pin_held(
        &self,
        mut source: Source<'_>,
        op: &Operation,
        journal: &PgPool,
        lead: &mut CursorLead,
    ) -> Result<(), FailoverError> {
        let cursor = op.source.cp_cursor;
        let mut guard = live::hold(journal, cursor).await.map_err(|_| CLOSED)?;
        Box::pin(guard.monitor(lead, async |witness, snapshot, check| {
            let mut state = Locked::acquire(self, op.operation_id, false).await?;
            let ready = Box::pin(state.live_ready()).await?;
            if state.stages.as_slice() != [ready.replay()?] || ready.observed.cursor != cursor {
                return Err(CLOSED);
            }
            ready.observed.check_journal(witness, snapshot)?;
            let digest = Box::pin(source.read(op, snapshot, state.pause, false, &ready)).await?;
            Box::pin(state.save_retained(op, digest)).await?;
            live::compare_current(journal, cursor, witness, snapshot)
                .await
                .map_err(|_| CLOSED)?;
            if Box::pin(source.read(op, snapshot, state.pause, true, &ready)).await? != digest {
                return Err(CLOSED);
            }
            // The final read may cross a process boundary. Compare a
            // fresh journal snapshot after that process has exited.
            live::compare_current(journal, cursor, witness, snapshot)
                .await
                .map_err(|_| CLOSED)?;
            state.check_live_pin().await?;
            check.confirm().await.map_err(|_| CLOSED)?;
            if let Source::Registered(registered) = &source {
                registered
                    .as_ref()
                    .ok_or(CLOSED)?
                    .check()
                    .map_err(|_| CLOSED)?;
            }
            state.tx.commit().await?;
            Ok::<_, FailoverError>(())
        }))
        .await
        .map_err(|_| CLOSED)??;
        guard.release().await.map_err(|_| CLOSED)
    }
}
