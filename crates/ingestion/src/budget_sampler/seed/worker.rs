//! Worker-side session for a single operation. Only this process holds
//! the cp_ingest pool and journal sampler options. The slot actor owns its
//! store and the operator receives typed results only.
use super::{
    Closed, FinalLedgerReceipt, Operation, PgSeedControlPlane, SeedEvent, SeedProducer,
    StagedInput, replay_seed, sink_actor::ActorSink,
};
use crate::{actor_socket::ACTOR_SOCKETS, journal_readback::NodeSlot};
use metrilark_metering::WindowConsistency;
use sqlx::Connection;
use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use uuid::Uuid;

type Producer = SeedProducer<ActorSink, PgSeedControlPlane>;

pub struct WorkerSeed {
    operation: Operation,
    slot: NodeSlot,
    options: PgConnectOptions,
    cp: PgPool,
    leader: Option<Producer>,
    #[cfg(feature = "test-hooks")]
    fixture: Option<super::sink_actor::Launcher>,
    events: std::sync::Arc<dyn Fn(SeedEvent) + Send + Sync>,
}

impl std::fmt::Debug for WorkerSeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerSeed")
            .field("slot", &self.slot)
            .field("connected", &self.leader.is_some())
            .finish_non_exhaustive()
    }
}

impl WorkerSeed {
    pub fn new(
        operation: Operation,
        slot: NodeSlot,
        options: PgConnectOptions,
        cp: PgPool,
        events: impl Fn(SeedEvent) + Send + Sync + 'static,
    ) -> Result<Self, Closed> {
        operation.validate()?;
        Ok(Self {
            operation,
            slot,
            options,
            cp,
            leader: None,
            #[cfg(feature = "test-hooks")]
            fixture: None,
            events: std::sync::Arc::new(events),
        })
    }

    /// Direct actor fixture for the two-node journal tests. Shipping
    /// builds always use the fixed worker socket of the configured slot.
    #[cfg(feature = "test-hooks")]
    pub fn with_test_launcher(mut self, launcher: super::sink_actor::Launcher) -> Self {
        self.fixture = Some(launcher);
        self
    }

    async fn sink(&mut self) -> Result<ActorSink, Closed> {
        #[cfg(feature = "test-hooks")]
        if let Some(launcher) = &self.fixture {
            return ActorSink::spawn(launcher, self.operation.operation_id, self.operation.target)
                .await;
        }
        ActorSink::connect_socket(
            ACTOR_SOCKETS,
            self.slot,
            self.operation.operation_id,
            self.operation.target,
        )
        .await
    }

    pub async fn producer(&mut self, operation: &Operation) -> Result<&mut Producer, Closed> {
        if operation != &self.operation {
            return Err(Closed::Provenance);
        }
        if self.leader.is_none() {
            let sink = self.sink().await?;
            let mut session = SeedProducer::connect(
                &self.options,
                PgSeedControlPlane::new(self.cp.clone()),
                sink,
            )
            .await?;
            let events = self.events.clone();
            session.on_event(move |event| events(event));
            self.leader = Some(session);
        }
        self.leader.as_mut().ok_or(Closed::Session)
    }

    /// The normal sampler may already be running. Never start a second
    /// writer, even briefly, to read an existing admission receipt.
    pub async fn replay(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
        pin: Uuid,
    ) -> Result<(StagedInput, WindowConsistency), Closed> {
        if operation != &self.operation {
            return Err(Closed::Provenance);
        }
        self.close().await?;
        let mut sink = self.sink().await?;
        let result = replay_seed(&self.options, &mut sink, operation, ledger, pin).await;
        let finished = sink.finish().await;
        let proof = result?;
        finished?;
        Ok(proof)
    }

    /// Detach before the first await. Even cancellation during close
    /// leaves no transaction or protocol stream available for reuse.
    pub async fn close(&mut self) -> Result<(), Closed> {
        if let Some(session) = self.leader.take() {
            let Producer {
                connection,
                cp,
                sink,
                ..
            } = session;
            drop(cp);
            connection.close().await.map_err(|_| Closed::Session)?;
            sink.finish().await?;
        }
        Ok(())
    }

    /// Drop the entire producer, including both database connections and
    /// the potentially mid-frame actor channel, on interrupted work.
    pub fn discard(&mut self) {
        self.leader = None;
    }
}
