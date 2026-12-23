//! One leased connection through the ingest transaction, with its wire state.
//!
//! `in_flight` is true from the moment a statement is sent until its reply
//! (success or a server error) has been read. A timeout or EOF leaves it true:
//! the connection state is unknown and only a physical discard is safe.
use super::deadlines::Clock;
use super::engine::PgJournalEngine;
use super::error::{EngineError, Persistence, Phase, Step, WriteFailure};
use super::hooks::Observed;
use super::keys::{BUSINESS_WINDOW_HOURS, EVENT_WINDOW_HOURS, window};
use super::lease::Lease;
use super::plan::{PreparedRequest, expect_rows};
use super::sql;
use super::types::{InsertPlan, JournalOrigin, KeyMatchRows};
use chrono::{DateTime, Utc};
use sqlx::Error;
use sqlx::pool::PoolConnection;
use std::future::Future;
use tokio::time::{Instant, sleep_until, timeout_at};

type Connection = PoolConnection<sqlx::Postgres>;
type Pinned<'c, T> = std::pin::Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'c>>;

pub(crate) struct Attempt<'a> {
    pub(crate) engine: &'a PgJournalEngine,
    lease: Lease,
    clock: Clock,
    transaction_by: Instant,
    in_transaction: bool,
    in_flight: bool,
    txid: Option<u64>,
}

impl<'a> Attempt<'a> {
    pub(crate) fn new(
        engine: &'a PgJournalEngine,
        lease: Lease,
        clock: Clock,
        now: Instant,
    ) -> Self {
        Self {
            transaction_by: clock.transaction_by(now, &engine.deadlines),
            engine,
            lease,
            clock,
            in_transaction: false,
            in_flight: false,
            txid: None,
        }
    }

    /// Runs one statement; `in_flight` stays set on a timeout or a non-server error.
    async fn send<T, F>(&mut self, deadline: Instant, run: F) -> Option<Result<T, Error>>
    where
        F: for<'c> FnOnce(&'c mut Connection) -> Pinned<'c, T>,
    {
        self.in_flight = true;
        let result = timeout_at(deadline, run(self.lease.connection()))
            .await
            .ok()?;
        match &result {
            Err(error) if error.as_database_error().is_none() => {}
            _ => self.in_flight = false,
        }
        Some(result)
    }

    /// One pre-COMMIT statement bounded by the transaction/ACK deadline.
    async fn statement<T, F>(
        &mut self,
        label: &'static str,
        step: Step,
        run: F,
    ) -> Result<T, EngineError>
    where
        F: for<'c> FnOnce(&'c mut Connection) -> Pinned<'c, T>,
    {
        let deadline = self.transaction_by;
        if Instant::now() >= deadline {
            return Err(self.deadline_error());
        }
        self.engine.hooks.observe(Observed::Statement(label));
        match self.send(deadline, run).await {
            Some(Ok(value)) => Ok(value),
            Some(Err(error)) => Err(EngineError::from_sqlx(&error, Phase::Transaction, step)),
            None => Err(self.deadline_error()),
        }
    }

    /// Nothing was committed: the transaction bound or, if earlier, the ACK bound.
    fn deadline_error(&self) -> EngineError {
        if self.clock.may_ack(Instant::now()) {
            EngineError::TransactionDeadline
        } else {
            EngineError::AckDeadline {
                persistence: Persistence::NotWritten,
            }
        }
    }

    fn expect_setting(
        &self,
        name: &'static str,
        actual: &str,
        expected: &str,
    ) -> Result<(), EngineError> {
        self.engine.hooks.observe(Observed::Setting(name, actual));
        if actual == expected {
            Ok(())
        } else {
            Err(EngineError::SessionInvariant(name))
        }
    }

    /// BEGIN READ COMMITTED and `SET LOCAL statement_timeout = '5s'`.
    pub(crate) async fn begin(&mut self) -> Result<(), EngineError> {
        self.statement("begin", Step::Other, |c| Box::pin(sql::begin(c)))
            .await?;
        self.in_transaction = true;
        let value = self
            .statement("set_local_statement_timeout", Step::Other, |c| {
                Box::pin(sql::local_statement_timeout(c))
            })
            .await?;
        // set_config echoes its argument: observed only; the effective LOCAL
        // value and the role default are checked by the session statement.
        self.engine
            .hooks
            .observe(Observed::Setting("statement_timeout", &value));
        Ok(())
    }

    /// First data statement: primary received_at sampled before the lock wait.
    pub(crate) async fn lock(
        &mut self,
        prepared: &PreparedRequest,
    ) -> Result<DateTime<Utc>, EngineError> {
        let step = Step::LockKeys {
            business_keys: prepared.has_business_keys,
        };
        let hashes = prepared.lock_hashes.clone();
        let received_at = self
            .statement("lock_keys", step, move |c| {
                Box::pin(async move { sql::lock_keys(c, &hashes).await })
            })
            .await?;
        self.engine.hooks.observe(Observed::ReceivedAt(received_at));
        Ok(received_at)
    }

    /// Admission only for the expected active generation and the exact
    /// ingest_writer session contract (LOGIN, sync commit, custom plans, UTC,
    /// timeouts). Returns whether the same statement saw a fresh published
    /// degradation in the global budget snapshot.
    pub(crate) async fn check_session(
        &mut self,
        origin: JournalOrigin,
    ) -> Result<bool, EngineError> {
        let session = self
            .statement("session", Step::Other, |c| Box::pin(sql::session(c)))
            .await?;
        let Some(session) = session else {
            return Err(EngineError::AdmissionClosed);
        };
        // This statement already ran on the leased backend. Record it before
        // admission refuses, so a known refusal stays on that same connection.
        self.engine
            .hooks
            .observe(Observed::BackendPid(session.backend_pid));
        check_admission(&session, origin)?;
        self.expect_setting("session_user", &session.session_user, sql::SESSION_USER)?;
        for ((name, actual), (_, expected)) in session.settings.iter().zip(sql::SESSION_SETTINGS) {
            self.expect_setting(name, actual, expected)?;
        }
        let current = JournalOrigin {
            dataset_id: session.dataset_id,
            activation_id: session.activation_id,
            epoch: session.epoch,
        };
        if session.phase != "active" || current != origin {
            return Err(EngineError::AdmissionClosed);
        }
        Ok(session.published_degraded)
    }

    /// Fresh READ COMMITTED statements, after every key of the batch is locked.
    pub(crate) async fn lookup(
        &mut self,
        prepared: &PreparedRequest,
        received_at: DateTime<Utc>,
    ) -> Result<KeyMatchRows, EngineError> {
        let mut matches = KeyMatchRows::default();
        let events = window(received_at, EVENT_WINDOW_HOURS);
        for group in &prepared.keys.events {
            let group = group.clone();
            let rows = self
                .statement("event_lookup", Step::Other, move |c| {
                    Box::pin(async move { sql::event_lookup(c, &group, events).await })
                })
                .await?;
            matches.events.extend(rows);
        }
        let businesses = window(received_at, BUSINESS_WINDOW_HOURS);
        for group in &prepared.keys.businesses {
            let group = group.clone();
            let rows = self
                .statement("business_lookup", Step::Other, move |c| {
                    Box::pin(async move { sql::business_lookup(c, &group, businesses).await })
                })
                .await?;
            matches.businesses.extend(rows);
        }
        Ok(matches)
    }

    /// Keys and records in the same transaction; then statement_timeout 0.
    pub(crate) async fn insert<O>(
        &mut self,
        plan: &InsertPlan<O>,
        received_at: DateTime<Utc>,
    ) -> Result<(), EngineError> {
        if !plan.event_keys.is_empty() {
            let keys = plan.event_keys.clone();
            let inserted = self
                .statement("insert_event_keys", Step::InsertKeys, move |c| {
                    Box::pin(async move { sql::insert_event_keys(c, received_at, &keys).await })
                })
                .await?;
            expect_rows(plan.event_keys.len(), inserted)?;
        }
        if !plan.business_keys.is_empty() {
            let keys = plan.business_keys.clone();
            let inserted = self
                .statement("insert_business_keys", Step::InsertKeys, move |c| {
                    Box::pin(async move { sql::insert_business_keys(c, received_at, &keys).await })
                })
                .await?;
            expect_rows(plan.business_keys.len(), inserted)?;
        }
        if !plan.records.is_empty() {
            self.txid = Some(
                self.statement("current_txid", Step::InsertRecords, |c| {
                    Box::pin(sql::current_txid(c))
                })
                .await?,
            );
            let records = plan.records.clone();
            let inserted = self
                .statement("insert_records", Step::InsertRecords, move |c| {
                    Box::pin(async move { sql::insert_records(c, received_at, &records).await })
                })
                .await?;
            expect_rows(plan.records.len(), inserted)?;
        }
        let value = self
            .statement("clear_statement_timeout", Step::Other, |c| {
                Box::pin(sql::clear_statement_timeout(c))
            })
            .await?;
        self.engine
            .hooks
            .observe(Observed::Setting("statement_timeout_before_commit", &value));
        Ok(())
    }

    /// COMMIT only while both the transaction and the ACK bound still hold;
    /// bounded by the ACK deadline. Any non-success is an unknown outcome.
    pub(crate) async fn commit(
        &mut self,
        epoch: i32,
        accepted_at: DateTime<Utc>,
        records: &[super::RecordInsert],
    ) -> Result<(), EngineError> {
        self.engine.hooks.before_commit().await;
        let now = Instant::now();
        if now >= self.transaction_by || !self.clock.may_ack(now) {
            return Err(self.deadline_error());
        }
        self.engine.hooks.observe(Observed::Statement("commit"));
        self.in_flight = true;
        // Armed only at COMMIT dispatch. Cancellation or an unknown reply
        // keeps the possibly committed rows; pre-COMMIT failures never arm it.
        let pending = self.txid.map(|txid| {
            PendingCommit::new(self.engine.delta.clone(), epoch, txid, records, accepted_at)
        });
        match timeout_at(self.clock.ack_by, sql::commit(self.lease.connection())).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                return Err(EngineError::from_sqlx(&error, Phase::Commit, Step::Other));
            }
            Err(_) => {
                return Err(EngineError::AckDeadline {
                    persistence: Persistence::Unknown,
                });
            }
        }
        self.in_flight = false;
        self.in_transaction = false;
        // No await is allowed between a successful COMMIT and the overlay.
        // In particular cancellation at after_commit/barrier/ACK retains usage.
        drop(pending);
        self.engine.hooks.after_commit().await;
        Ok(())
    }

    /// After COMMIT (with or without inserts): wait until the synchronous
    /// standby flushed `L`, polling every 5 ms, at most 2 s and never past
    /// the ACK bound (ADR-0001 §7, 2-01 S4). NULL closes the response. With
    /// inserts every failure reports the rows as committed without ACK.
    pub(crate) async fn barrier(&mut self, records_inserted: usize) -> Result<(), EngineError> {
        let persistence = if records_inserted == 0 {
            Persistence::NotWritten
        } else {
            Persistence::CommittedWithoutAck
        };
        self.engine.hooks.observe(Observed::Statement("flush_lsn"));
        let deadline = self
            .clock
            .barrier_by(Instant::now(), &self.engine.deadlines);
        let target = self
            .barrier_step(deadline, persistence, |c| Box::pin(sql::flush_lsn(c)))
            .await?
            .ok_or_else(|| barrier_unavailable(persistence))?;
        loop {
            self.engine
                .hooks
                .observe(Observed::Statement("standby_flush_lsn"));
            match self
                .barrier_step(deadline, persistence, |c| {
                    Box::pin(sql::standby_flush_lsn(c))
                })
                .await?
            {
                None => return Err(EngineError::StandbyLsnUnavailable { persistence }),
                Some(flushed) if flushed >= target => return Ok(()),
                Some(_) => {}
            }
            // A poll starts only with at least 50 ms left, so the barrier
            // expires between polls (nothing in flight, the connection is
            // reused); a poll cut by the deadline is still discarded.
            let next = Instant::now() + self.engine.deadlines.barrier_poll;
            if !self.engine.deadlines.may_poll(next, deadline) {
                return Err(self.barrier_expired(persistence));
            }
            sleep_until(next).await;
        }
    }

    async fn barrier_step<T, F>(
        &mut self,
        deadline: Instant,
        persistence: Persistence,
        run: F,
    ) -> Result<T, EngineError>
    where
        F: for<'c> FnOnce(&'c mut Connection) -> Pinned<'c, T>,
    {
        match self.send(deadline, run).await {
            Some(Ok(value)) => Ok(value),
            Some(Err(error)) if persistence == Persistence::CommittedWithoutAck => {
                Err(EngineError::BarrierFailed {
                    sqlstate: error
                        .as_database_error()
                        .and_then(|database| database.code())
                        .map(|code| code.into_owned()),
                })
            }
            Some(Err(error)) => Err(EngineError::from_sqlx(&error, Phase::Barrier, Step::Other)),
            None => Err(self.barrier_expired(persistence)),
        }
    }

    fn barrier_expired(&self, persistence: Persistence) -> EngineError {
        if self.clock.may_ack(Instant::now()) {
            EngineError::LsnBarrier { persistence }
        } else {
            EngineError::AckDeadline { persistence }
        }
    }

    /// The last check before ACK; the connection is idle and goes back to the pool.
    /// Nothing is in flight and the transaction has ended: reused either way.
    pub(crate) fn acknowledge(self, records_inserted: usize) -> Result<(), EngineError> {
        let result = ack_result(self.clock, Instant::now(), records_inserted);
        self.lease.release();
        result
    }

    /// The barrier was skipped under a published degradation (trace only).
    pub(crate) fn skip_barrier(&self) {
        self.engine.hooks.observe(Observed::BarrierSkipped);
    }

    /// Failure path. Known state: ROLLBACK (if in a transaction) within the
    /// rollback bound, then the connection is reused. Unknown state, a failed
    /// or late ROLLBACK: the lease is dropped, i.e. physically discarded.
    pub(crate) async fn abandon<E>(mut self, failure: WriteFailure<E>) -> WriteFailure<E> {
        if self.in_flight {
            return failure;
        }
        if self.in_transaction {
            let deadline = Instant::now() + self.engine.deadlines.rollback;
            self.engine.hooks.observe(Observed::Statement("rollback"));
            match self.send(deadline, |c| Box::pin(sql::rollback(c))).await {
                Some(Ok(())) => {}
                _ => return failure,
            }
        }
        if matches!(
            failure,
            WriteFailure::Engine(EngineError::SessionInvariant(_))
        ) {
            // A session property (role defaults live as long as the
            // connection): never reuse it; close it gracefully, bounded.
            self.lease.close(self.engine.deadlines.rollback).await;
            return failure;
        }
        self.lease.release();
        failure
    }
}

/// Drop runs even when the caller cancels while COMMIT's reply is in flight.
pub(super) struct PendingCommit {
    delta: super::LocalDelta,
    epoch: i32,
    txid: u64,
    cells: Vec<super::QuotaCell>,
    accepted_at: DateTime<Utc>,
}
impl PendingCommit {
    pub(super) fn new(
        delta: super::LocalDelta,
        epoch: i32,
        txid: u64,
        records: &[super::RecordInsert],
        accepted_at: DateTime<Utc>,
    ) -> Self {
        Self {
            delta,
            epoch,
            txid,
            accepted_at,
            cells: records
                .iter()
                .map(|record| super::QuotaCell {
                    organization_id: record.organization_id,
                    env_kind: record.env_kind,
                    source_class: record.source_class,
                    bill_class: record.bill_class,
                })
                .collect(),
        }
    }
}
impl Drop for PendingCommit {
    fn drop(&mut self) {
        // An unknown COMMIT outcome may still be durable; keep this conservative
        // overcount until a newer sampler cut proves the transaction counted.
        self.delta
            .record(self.epoch, self.txid, &self.cells, self.accepted_at);
    }
}

/// Shared ACK decision; a late response cannot remove committed rows.
pub(crate) fn ack_result(
    clock: Clock,
    now: Instant,
    records_inserted: usize,
) -> Result<(), EngineError> {
    if clock.may_ack(now) {
        return Ok(());
    }
    Err(EngineError::AckDeadline {
        persistence: if records_inserted == 0 {
            Persistence::NotWritten
        } else {
            Persistence::CommittedWithoutAck
        },
    })
}

/// `pg_current_wal_flush_lsn()` returned NULL (never on a primary).
fn barrier_unavailable(persistence: Persistence) -> EngineError {
    if persistence == Persistence::NotWritten {
        EngineError::JournalUnavailable { sqlstate: None }
    } else {
        EngineError::BarrierFailed { sqlstate: None }
    }
}

/// A privacy close must not erase an active foreign epoch from the same read.
fn check_admission(session: &sql::Session, origin: JournalOrigin) -> Result<(), EngineError> {
    if session.phase == "active" && session.epoch != origin.epoch {
        return Err(EngineError::EpochChanged {
            actual: session.epoch,
        });
    }
    if session.admission_closed {
        return Err(EngineError::AdmissionClosed);
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests_attempt.rs"]
mod tests;
