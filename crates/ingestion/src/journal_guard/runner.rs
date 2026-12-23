//! The guard loop: one tick per second, finished before a stop signal is
//! honoured, so a stop never cuts a mode switch between its statements.
use super::GuardError;
use super::events::GuardEvent;
use super::gauges;
use super::machine::{Machine, Mode};
use super::sql;
use super::startup::{AllowDegraded, LastRow, Reconcile, STANDBY_NAMES, reconcile};
use super::textfile::Textfile;
use super::timings::GuardTimings;
use sqlx::Error;
use sqlx::PgPool;
use std::collections::BTreeSet;
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::{Instant, MissedTickBehavior};

/// Where the guard runs: its PGDATA volume and the product timings.
#[derive(Clone, Debug)]
pub struct GuardConfig {
    pub pgdata: PathBuf,
    pub timings: GuardTimings,
    /// Where to publish the gauges for node_exporter, when configured.
    pub textfile: Option<Textfile>,
}

/// Runs until `shutdown` resolves (its value names the signal) or a fatal
/// start-up/runtime refusal. Every event goes to `sink`.
pub async fn run<F, S>(
    pool: PgPool,
    config: GuardConfig,
    shutdown: F,
    sink: S,
) -> Result<(), GuardError>
where
    F: Future<Output = &'static str>,
    S: FnMut(GuardEvent),
{
    gauges::zero();
    let mut guard = Guard::new(pool, config, sink);
    guard.emit(GuardEvent::Started {
        timings: guard.config.timings,
    });
    let mut ticks = tokio::time::interval(guard.config.timings.tick);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            biased;
            signal = &mut shutdown => {
                guard.emit(GuardEvent::Stopping { signal });
                return Ok(());
            }
            _ = ticks.tick() => {}
        }
        guard.tick().await?;
        guard.publish_textfile().await;
    }
}

/// Parameter value still to be applied after a logged switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    Clear,
}

impl Pending {
    /// Degraded is published but the effective value is `'journal_standby'`
    /// (a failed ALTER after the log row, or a manual change): clear it again.
    fn for_observed(mode: Mode, parameter: &str) -> Option<Self> {
        (mode == Mode::Degraded && parameter == STANDBY_NAMES).then_some(Self::Clear)
    }
}

enum Node {
    /// Not yet known (start-up) or just promoted: reconcile first.
    Unknown,
    Standby,
    Primary(Box<Machine>),
}

struct Guard<S> {
    pool: PgPool,
    config: GuardConfig,
    sink: S,
    allow: Option<AllowDegraded>,
    node: Node,
    pending: Option<Pending>,
    retention_at: Option<Instant>,
    failing: BTreeSet<&'static str>,
    /// First observation of the current run of an empty parameter.
    names_empty_since: Option<Instant>,
}

impl<S: FnMut(GuardEvent)> Guard<S> {
    fn new(pool: PgPool, config: GuardConfig, sink: S) -> Self {
        Self {
            pool,
            config,
            sink,
            allow: None,
            node: Node::Unknown,
            pending: None,
            retention_at: None,
            failing: BTreeSet::new(),
            names_empty_since: None,
        }
    }

    /// Every tick, standby ticks included. A failure is reported once until
    /// the next success and never stops the guard: a stale file shows up as
    /// an old heartbeat, which is what the alert reads.
    async fn publish_textfile(&mut self) {
        let Some(textfile) = self.config.textfile.clone() else {
            return;
        };
        let written = tokio::task::spawn_blocking(move || textfile.publish()).await;
        if matches!(written, Ok(Ok(()))) {
            self.succeeded("textfile");
        } else if self.failing.insert("textfile") {
            self.emit(GuardEvent::StepFailed {
                step: "textfile",
                sqlstate: None,
            });
        }
    }

    fn emit(&mut self, event: GuardEvent) {
        (self.sink)(event);
    }

    /// A failing step is reported once until it succeeds again.
    fn failed(&mut self, step: &'static str, error: &Error) {
        if self.failing.insert(step) {
            let sqlstate = sql::sqlstate(error);
            self.emit(GuardEvent::StepFailed { step, sqlstate });
        }
    }

    fn succeeded(&mut self, step: &'static str) {
        self.failing.remove(step);
    }

    async fn tick(&mut self) -> Result<(), GuardError> {
        let Some(allow) = self.check_session().await? else {
            return Ok(());
        };
        let recovery = match sql::in_recovery(&self.pool).await {
            Ok(recovery) => recovery,
            Err(error) => {
                self.failed("node", &error);
                return Ok(());
            }
        };
        self.succeeded("node");
        if recovery {
            if !matches!(self.node, Node::Standby) {
                self.node = Node::Standby;
                // The primary's guard publishes the mode; this one none.
                gauges::synchronous();
                self.names_empty_since = None;
                gauges::standby_names_empty(Duration::ZERO);
                self.emit(GuardEvent::StandbyNode);
            }
            return Ok(());
        }
        if !matches!(self.node, Node::Primary(_)) {
            if matches!(self.node, Node::Standby) {
                self.emit(GuardEvent::PrimaryNode);
            }
            let Some(machine) = self.reconcile(allow).await? else {
                return Ok(());
            };
            self.node = Node::Primary(Box::new(machine));
        }
        self.mode_step().await?;
        self.reap().await;
        self.heartbeat().await;
        self.retention().await;
        Ok(())
    }

    /// Session contract, read once per start: LOGIN journal_guard with
    /// `synchronous_commit = local`; `journal.allow_degraded` is fixed here.
    async fn check_session(&mut self) -> Result<Option<AllowDegraded>, GuardError> {
        if let Some(allow) = self.allow {
            return Ok(Some(allow));
        }
        let session = match sql::session(&self.pool).await {
            Ok(session) => session,
            Err(error) => {
                self.failed("session", &error);
                return Ok(None);
            }
        };
        self.succeeded("session");
        if session.session_user != "journal_guard" {
            return Err(GuardError::SessionInvariant("session_user"));
        }
        if session.synchronous_commit != "local" {
            return Err(GuardError::SessionInvariant("synchronous_commit"));
        }
        let allow = AllowDegraded::parse(session.allow_degraded.as_deref());
        self.emit(GuardEvent::AllowDegraded {
            value: allow.code(),
        });
        self.allow = Some(allow);
        Ok(Some(allow))
    }

    /// Start-up (or post-promotion) reconciliation by [`reconcile`].
    async fn reconcile(&mut self, allow: AllowDegraded) -> Result<Option<Machine>, GuardError> {
        let last = match sql::last_state(&self.pool).await {
            Ok(last) => last,
            Err(error) => {
                self.failed("reconcile", &error);
                return Ok(None);
            }
        };
        let age = Duration::from_millis(u64::try_from(last.age_ms.unwrap_or(0)).unwrap_or(0));
        let row = match last.mode.as_deref() {
            None => LastRow::None,
            Some("degraded") => LastRow::Degraded { age },
            Some(_) => LastRow::Synchronous,
        };
        let decision = reconcile(&last.parameter, row, allow.permits());
        if decision == Reconcile::UnknownParameter {
            return Err(GuardError::UnknownParameter);
        }
        let started = self.apply_reconcile(decision).await;
        if let Err(error) = &started {
            self.failed("reconcile", error);
            return Ok(None);
        }
        self.succeeded("reconcile");
        self.emit(GuardEvent::Reconciled {
            decision: decision.code(),
        });
        Ok(started.ok())
    }

    /// The decided log row first, then ALTER SYSTEM with the decided value
    /// and reload, for every decision (idempotent; aligns auto.conf).
    async fn apply_reconcile(&mut self, decision: Reconcile) -> Result<Machine, Error> {
        let now = Instant::now();
        let timings = self.config.timings;
        let allow = self.allow.is_some_and(AllowDegraded::permits);
        if decision == Reconcile::RecordUnloggedDegrade {
            sql::log_degraded(&self.pool, None).await?;
            self.emit(GuardEvent::Degraded {
                cause: "unlogged_at_start",
                from_lsn: None,
            });
        }
        if let Some(value) = decision.parameter() {
            self.set_standby_names(value).await?;
        }
        let (mode, entered_at) = match decision {
            Reconcile::Synchronous | Reconcile::UnknownParameter => {
                gauges::synchronous();
                (Mode::Synchronous, None)
            }
            Reconcile::ContinueDegraded { age } => {
                gauges::degraded(age);
                // The parameter was cleared right after that row.
                self.names_empty_since = Some(now.checked_sub(age).unwrap_or(now));
                (Mode::Degraded, entered(now, age, &timings))
            }
            Reconcile::RecordUnloggedDegrade => {
                gauges::degraded(Duration::ZERO);
                (Mode::Degraded, Some(now))
            }
            Reconcile::RestoreSynchronous => {
                gauges::synchronous();
                self.emit(GuardEvent::RestoredSynchronous);
                (Mode::Synchronous, None)
            }
            Reconcile::FinishReturn { age } => {
                gauges::degraded(age);
                self.emit(GuardEvent::ReturnStarted);
                (
                    Mode::Returning { to_lsn: None },
                    entered(now, age, &timings),
                )
            }
        };
        Ok(Machine::new(timings, allow, mode, entered_at))
    }

    /// ALTER SYSTEM to one of the two fixed values, then reload.
    async fn set_standby_names(&self, value: &str) -> Result<(), Error> {
        if value.is_empty() {
            sql::clear_standby_names(&self.pool).await?;
        } else {
            sql::restore_standby_names(&self.pool).await?;
        }
        if sql::reload(&self.pool).await? {
            Ok(())
        } else {
            Err(Error::Protocol("pg_reload_conf returned false".into()))
        }
    }
}

/// Monotonic instant of an entry `age` ago; before the monotonic origin the
/// spacing is already over only if `age` covers it.
fn entered(now: Instant, age: Duration, timings: &GuardTimings) -> Option<Instant> {
    match now.checked_sub(age) {
        Some(at) => Some(at),
        None if age >= timings.return_spacing => None,
        None => Some(now),
    }
}

mod steps;

impl<S> std::fmt::Debug for Guard<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guard").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::{Mode, Pending};

    #[test]
    fn degraded_with_an_effective_standby_name_clears_it_again() {
        assert_eq!(
            Pending::for_observed(Mode::Degraded, "journal_standby"),
            Some(Pending::Clear)
        );
        assert_eq!(Pending::for_observed(Mode::Degraded, ""), None);
        for mode in [Mode::Synchronous, Mode::Returning { to_lsn: None }] {
            assert_eq!(
                Pending::for_observed(mode, "journal_standby"),
                None,
                "{mode:?}"
            );
            assert_eq!(Pending::for_observed(mode, ""), None, "{mode:?}");
        }
    }
}
