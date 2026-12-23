//! Primary-only steps of a tick: mode switch, reaper, heartbeat, retention.
use super::{Guard, Node, Pending};
use crate::journal_guard::GuardError;
use crate::journal_guard::disk;
use crate::journal_guard::events::{GuardEvent, format_lsn};
use crate::journal_guard::gauges;
use crate::journal_guard::machine::{Action, Machine, Observation};
use crate::journal_guard::sql;
use crate::journal_guard::startup::STANDBY_NAMES;
use crate::journal_guard::timings::RETURN_LAG_BYTES;
use std::time::Duration;
use tokio::time::Instant;

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// Closed role set of the reaper statement.
fn role_code(role: &str) -> &'static str {
    match role {
        "ingest_writer" => "ingest_writer",
        "journal_maint" => "journal_maint",
        "ledger_journal" => "ledger_journal",
        "budget_sampler" => "budget_sampler",
        "failover" => "failover",
        _ => "other",
    }
}

impl<S: FnMut(GuardEvent)> Guard<S> {
    fn machine(&mut self) -> Option<&mut Machine> {
        match &mut self.node {
            Node::Primary(machine) => Some(machine),
            Node::Unknown | Node::Standby => None,
        }
    }

    /// Observe, finish a pending parameter switch, decide and execute.
    pub(super) async fn mode_step(&mut self) -> Result<(), GuardError> {
        let timings = self.config.timings;
        let seen = sql::observe(&self.pool, RETURN_LAG_BYTES, millis(timings.syncrep_entry)).await;
        let seen = match seen {
            Ok(seen) => seen,
            Err(error) => {
                self.failed("observe", &error);
                return Ok(());
            }
        };
        self.succeeded("observe");
        if seen.parameter != STANDBY_NAMES && !seen.parameter.is_empty() {
            return Err(GuardError::UnknownParameter);
        }
        self.track_standby_names(seen.parameter.is_empty());
        let mode = self.machine().map(|machine| machine.mode());
        if let Some(pending) = mode.and_then(|mode| Pending::for_observed(mode, &seen.parameter)) {
            self.pending = Some(pending);
        }
        if self.pending == Some(Pending::Clear) {
            if seen.parameter.is_empty() {
                self.pending = None;
            } else {
                self.switch("clear", "").await;
                return Ok(());
            }
        }
        let observation = Observation {
            at: Instant::now(),
            sync_streaming: seen.sync_streaming,
            sync_flush: seen.sync_flush,
            syncrep_stalled: seen.syncrep_stalled,
            return_ready: seen.return_ready,
        };
        let Some(action) = self.machine().map(|machine| machine.step(observation)) else {
            return Ok(());
        };
        self.execute(action, observation.at).await;
        Ok(())
    }

    /// The gauge of an empty parameter: 0 while it is `'journal_standby'`.
    fn track_standby_names(&mut self, empty: bool) {
        let now = Instant::now();
        let since = if empty {
            *self.names_empty_since.get_or_insert(now)
        } else {
            self.names_empty_since = None;
            now
        };
        gauges::standby_names_empty(now.duration_since(since));
    }

    /// ALTER SYSTEM + reload; a failure is reported and retried next tick.
    async fn switch(&mut self, step: &'static str, value: &str) -> bool {
        match self.set_standby_names(value).await {
            Ok(()) => {
                self.succeeded(step);
                true
            }
            Err(error) => {
                self.failed(step, &error);
                false
            }
        }
    }

    fn confirm(&mut self, action: Action, at: Instant) {
        if let Some(machine) = self.machine() {
            machine.confirm(action, at);
        }
    }

    async fn execute(&mut self, action: Action, at: Instant) {
        match action {
            Action::Wait => {}
            Action::Enter { cause, from_lsn } => {
                self.enter(action, at, cause.code(), from_lsn).await
            }
            Action::Refuse { cause } => self.emit(GuardEvent::DegradeForbidden {
                cause: cause.code(),
            }),
            Action::StartReturn => {
                if self.switch("return", STANDBY_NAMES).await {
                    self.confirm(action, at);
                    self.emit(GuardEvent::ReturnStarted);
                }
            }
            Action::SampleReturnLsn => self.sample_return().await,
            Action::CloseReturn {
                to_lsn,
                caught_up_lsn,
            } => self.close_return(action, at, to_lsn, caught_up_lsn).await,
            Action::AbortReturn { cause } => {
                if self.switch("abort_return", "").await {
                    self.confirm(action, at);
                    self.emit(GuardEvent::ReturnAborted {
                        cause: cause.code(),
                    });
                }
            }
        }
    }

    /// Publication first (ADR-0001 §3, 2-01 S4 Р3): the degraded row, then
    /// the parameter. A failed ALTER/reload stays pending, never re-logged.
    async fn enter(
        &mut self,
        action: Action,
        at: Instant,
        cause: &'static str,
        from_lsn: Option<u64>,
    ) {
        if let Err(error) = sql::log_degraded(&self.pool, from_lsn.map(format_lsn)).await {
            self.failed("log_degraded", &error);
            return;
        }
        self.succeeded("log_degraded");
        gauges::degraded(Duration::ZERO);
        self.confirm(action, at);
        self.emit(GuardEvent::Degraded { cause, from_lsn });
        if !self.switch("clear", "").await {
            self.pending = Some(Pending::Clear);
        }
    }

    async fn sample_return(&mut self) {
        match sql::current_wal_lsn(&self.pool).await {
            Ok(Some(to_lsn)) => {
                self.succeeded("return_lsn");
                if let Some(machine) = self.machine() {
                    machine.sampled(to_lsn);
                }
                self.emit(GuardEvent::ReturnLsn { to_lsn });
            }
            Ok(None) => {}
            Err(error) => self.failed("return_lsn", &error),
        }
    }

    /// The window closes only after the standby flushed `to_lsn`.
    async fn close_return(&mut self, action: Action, at: Instant, to_lsn: u64, caught_up_lsn: u64) {
        let logged =
            sql::log_synchronous(&self.pool, format_lsn(to_lsn), format_lsn(caught_up_lsn)).await;
        if let Err(error) = logged {
            self.failed("log_synchronous", &error);
            return;
        }
        self.succeeded("log_synchronous");
        gauges::synchronous();
        self.confirm(action, at);
        self.emit(GuardEvent::Synchronous {
            to_lsn,
            caught_up_lsn,
        });
    }

    /// `pg_terminate_backend` only (ADR-0001 §7): a cancelled SyncRep wait
    /// would COMMIT before the standby flush.
    pub(super) async fn reap(&mut self) {
        let timings = self.config.timings;
        let reaped = sql::reap(
            &self.pool,
            millis(timings.reaper_xact),
            millis(timings.sampler_xact),
        )
        .await;
        match reaped {
            Ok(rows) => {
                self.succeeded("reaper");
                for (pid, role, signalled) in rows {
                    if signalled {
                        let role = role_code(&role);
                        self.emit(GuardEvent::Terminated { pid, role });
                    }
                }
            }
            Err(error) => self.failed("reaper", &error),
        }
    }

    /// statvfs of the PGDATA volume every tick (≤ 5 s by ADR-0001 §9).
    pub(super) async fn heartbeat(&mut self) {
        let free = match disk::free_bytes(&self.config.pgdata) {
            Ok(free) => free,
            Err(_) => {
                if self.failing.insert("disk") {
                    self.emit(GuardEvent::StepFailed {
                        step: "disk",
                        sqlstate: None,
                    });
                }
                return;
            }
        };
        self.succeeded("disk");
        match sql::heartbeat(&self.pool, free).await {
            Ok(()) => {
                self.succeeded("heartbeat");
                gauges::heartbeat_written();
            }
            Err(error) => self.failed("heartbeat", &error),
        }
    }

    /// К-37: hourly, starting with the first primary tick.
    pub(super) async fn retention(&mut self) {
        let now = Instant::now();
        let every = self.config.timings.retention_every;
        if self
            .retention_at
            .is_some_and(|last| now.duration_since(last) < every)
        {
            return;
        }
        match sql::retention(&self.pool).await {
            Ok(rows) => {
                self.succeeded("retention");
                self.retention_at = Some(now);
                if rows > 0 {
                    self.emit(GuardEvent::RetentionDeleted { rows });
                }
            }
            Err(error) => self.failed("retention", &error),
        }
    }
}
