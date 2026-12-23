//! The ingest transaction (see the module documentation for the steps).
use super::attempt::Attempt;
use super::deadlines::{Clock, Deadlines};
use super::error::{EngineError, Phase, Step, WriteFailure};
use super::hooks::Hooks;
use super::lease::Lease;
use super::plan::PreparedRequest;
use super::types::{
    AckDurability, DurabilityBarrier, InsertPlan, JournalOrigin, ResolveInput, WriteOutcome,
    WriteRequest,
};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::time::{Instant, timeout_at};

/// PostgreSQL writer over a pool of actual `ingest_writer` LOGIN sessions.
#[derive(Debug, Clone)]
pub struct PgJournalEngine {
    pub(crate) pool: PgPool,
    pub(crate) deadlines: Deadlines,
    pub(crate) hooks: Hooks,
    discarded: Arc<AtomicU64>,
    pub(crate) delta: super::LocalDelta,
}

/// A committed transaction waiting for its ACK decision.
struct Committed<O> {
    output: O,
    received_at: DateTime<Utc>,
    records_inserted: usize,
    durability: AckDurability,
}

impl PgJournalEngine {
    pub fn new(pool: PgPool) -> Self {
        Self::build(pool, Deadlines::PRODUCTION, Hooks::default())
    }

    /// Active `journal_meta` row. The adapter loads it before BEGIN.
    pub async fn load_origin(&self) -> Result<JournalOrigin, sqlx::Error> {
        super::sql::load_origin(&self.pool).await
    }

    /// Active `journal_meta` row, `None` when there is no active one.
    pub async fn active_origin(&self) -> Result<Option<JournalOrigin>, sqlx::Error> {
        super::sql::active_origin(&self.pool).await
    }

    #[cfg(feature = "test-hooks")]
    pub fn with_test_hooks(
        pool: PgPool,
        deadlines: Deadlines,
        hooks: super::hooks::TestHooks,
    ) -> Self {
        Self::build(pool, deadlines, hooks)
    }

    fn build(pool: PgPool, deadlines: Deadlines, hooks: Hooks) -> Self {
        Self {
            pool,
            deadlines,
            hooks,
            discarded: Arc::new(AtomicU64::new(0)),
            delta: super::LocalDelta::default(),
        }
    }

    /// Connections physically discarded instead of returned to the pool.
    pub fn discarded_connections(&self) -> u64 {
        self.discarded.load(Ordering::SeqCst)
    }

    /// One complete ingest transaction. `resolve` runs under the key locks on
    /// the fresh lookup; its refusal rolls back and is returned unchanged.
    ///
    /// A failure in a known connection state (server error reply, engine
    /// check, nothing in flight) rolls back within 1 s and keeps the
    /// connection; EOF, a timeout during a statement, a dropped future or an
    /// unknown COMMIT discard it physically.
    pub async fn write<O, E, R>(
        &self,
        request: WriteRequest,
        resolve: R,
    ) -> Result<WriteOutcome<O>, WriteFailure<E>>
    where
        R: FnOnce(ResolveInput<'_>) -> Result<InsertPlan<O>, E> + Send,
    {
        self.write_observed(request, resolve)
            .await
            .map_err(|failure| match failure {
                WriteFailure::Engine(EngineError::EpochChanged { .. }) => {
                    WriteFailure::Engine(EngineError::AdmissionClosed)
                }
                other => other,
            })
    }

    /// Adapter path retains the epoch observed inside the transaction. The
    /// public engine API keeps its historical AdmissionClosed disposition.
    pub(crate) async fn write_observed<O, E, R>(
        &self,
        request: WriteRequest,
        resolve: R,
    ) -> Result<WriteOutcome<O>, WriteFailure<E>>
    where
        R: FnOnce(ResolveInput<'_>) -> Result<InsertPlan<O>, E> + Send,
    {
        if let Some(error) = self.hooks.failure_before_begin() {
            return Err(WriteFailure::Engine(error));
        }
        let prepared = PreparedRequest::new(request.keys)?;
        let clock = Clock::new(request.body_completed, &self.deadlines);
        let mut attempt = self.acquire(clock).await?;
        let scope = Scope {
            origin: request.origin,
            barrier: request.barrier,
        };
        match transact(&mut attempt, &prepared, scope, resolve).await {
            Ok(done) => {
                attempt.acknowledge(done.records_inserted)?;
                Ok(WriteOutcome {
                    output: done.output,
                    received_at: done.received_at,
                    records_inserted: done.records_inserted,
                    durability: done.durability,
                })
            }
            Err(failure) => Err(attempt.abandon(failure).await),
        }
    }

    /// A connection only if BEGIN can still be sent within 2 s of the body.
    async fn acquire(&self, clock: Clock) -> Result<Attempt<'_>, EngineError> {
        if !clock.may_begin(Instant::now()) {
            return Err(EngineError::BeginDeadline);
        }
        let acquired = timeout_at(clock.begin_by, self.pool.acquire()).await;
        let connection = match acquired {
            Err(_) => return Err(EngineError::PoolExhausted),
            Ok(Err(error)) => {
                return Err(EngineError::from_sqlx(&error, Phase::Connect, Step::Other));
            }
            Ok(Ok(connection)) => connection,
        };
        let lease = Lease::new(connection, Arc::clone(&self.discarded));
        let now = Instant::now();
        if !clock.may_begin(now) {
            lease.release(); // Idle and outside a transaction: safe to reuse.
            return Err(EngineError::BeginDeadline);
        }
        Ok(Attempt::new(self, lease, clock, now))
    }
}

/// Expected journal identity and the caller's barrier allowance.
#[derive(Clone, Copy)]
struct Scope {
    origin: JournalOrigin,
    barrier: DurabilityBarrier,
}

/// BEGIN … COMMIT, then the durability barrier unless the transaction read a
/// fresh published degradation and the caller allowed the skip.
async fn transact<O, E, R>(
    attempt: &mut Attempt<'_>,
    prepared: &PreparedRequest,
    scope: Scope,
    resolve: R,
) -> Result<Committed<O>, WriteFailure<E>>
where
    R: FnOnce(ResolveInput<'_>) -> Result<InsertPlan<O>, E> + Send,
{
    attempt.begin().await?;
    let received_at = attempt.lock(prepared).await?;
    attempt.engine.hooks.after_locks(received_at).await;
    let published_degraded = attempt.check_session(scope.origin).await?;
    let matches = attempt.lookup(prepared, received_at).await?;
    let plan = resolve(ResolveInput {
        received_at,
        matches: &matches,
    })
    .map_err(WriteFailure::Refused)?;
    prepared.check_plan(&plan, &matches)?;
    attempt.insert(&plan, received_at).await?;
    attempt
        .commit(scope.origin.epoch, received_at, &plan.records)
        .await?;
    let records_inserted = plan.records.len();
    let durability = if scope.barrier.required(published_degraded) {
        attempt.barrier(records_inserted).await?;
        AckDurability::StandbyFlushed
    } else {
        attempt.skip_barrier();
        AckDurability::PublishedDegraded
    };
    Ok(Committed {
        output: plan.output,
        received_at,
        records_inserted,
        durability,
    })
}
