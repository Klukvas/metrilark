//! The sampler loop of one ingestion instance (ADR-0001 §9: «задача внутри
//! обоих экземпляров ingestion, активна у лидера по advisory lock»).
//!
//! Every tick (5 s): without a session, connect; as a follower, write the own
//! heartbeat and try the leader lock; as the leader, first the ⊥ cursor and
//! the recount (once per leadership), then due key tasks, one cycle and one
//! audit step; a cycle cut by its limits is followed at once by the next one
//! (at most 20 s in a row). A lost or unknown connection ends the leadership
//! at once. Leadership uses session advisory lock `(10601, 5)`, taken through
//! `journal.sampler_leader_try()` (direct advisory functions are revoked).
use super::config::SamplerConfig;
use super::cursor_lag::{self, CursorLag};
use super::cycle::Cycle;
use super::error::SamplerError;
use super::events::SamplerEvent;
use super::hook::SamplerCycleHook;
use super::hooks::Hooks;
use super::horizon::HorizonRing;
use super::keys::KeyPlanner;
use super::leader::{bounded, close, connect, try_lead};
use super::maintenance::{Audit, KeySizes, keys};
use super::pacing::{RECOUNT_BACKOFF_MIN, catch_up, next_recount_backoff};
use super::recount::RecountError;
use super::refusal::SessionRefusal;
use super::replay_depth::LeaderReading;
use super::sql;
use super::start::{prepare, recount};
use super::types::SamplerState;
use super::volume::FreeSource;
use sqlx::PgConnection;
use sqlx::postgres::PgConnectOptions;
use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, MissedTickBehavior};

/// Client bound of one cycle, of the key tasks and of one audit step.
pub(super) const STEP_BOUND: Duration = Duration::from_secs(30);

/// Runs until `shutdown` resolves (its value names the signal) or a fatal
/// session refusal. Every event goes to `sink`; the lock is released on stop.
/// Each accepted session is reported to `refusal` (4-08 D-9).
pub async fn run<H, F, S>(
    options: PgConnectOptions,
    config: SamplerConfig,
    hook: H,
    refusal: Arc<SessionRefusal>,
    shutdown: F,
    sink: S,
) -> Result<(), SamplerError>
where
    H: SamplerCycleHook,
    F: Future<Output = &'static str>,
    S: FnMut(SamplerEvent),
{
    let sampler = Sampler::new(options, config, hook, Hooks::default(), sink).with_refusal(refusal);
    drive(sampler, shutdown).await
}

/// [`run`] with E6 test hooks (gates and trace).
#[cfg(feature = "test-hooks")]
pub async fn run_with_test_hooks<H, F, S>(
    options: PgConnectOptions,
    config: SamplerConfig,
    hook: H,
    hooks: super::hooks::SamplerTestHooks,
    shutdown: F,
    sink: S,
) -> Result<(), SamplerError>
where
    H: SamplerCycleHook,
    F: Future<Output = &'static str>,
    S: FnMut(SamplerEvent),
{
    drive(Sampler::new(options, config, hook, hooks, sink), shutdown).await
}

async fn drive<H, F, S>(mut sampler: Sampler<H, S>, shutdown: F) -> Result<(), SamplerError>
where
    H: SamplerCycleHook,
    F: Future<Output = &'static str>,
    S: FnMut(SamplerEvent),
{
    let config = &sampler.config;
    let started = SamplerEvent::Started {
        timings: config.timings(),
        cycle_rows: config.cycle_rows(),
        cycle_bytes: config.cycle_bytes(),
    };
    sampler.emit(started);
    let mut ticks = tokio::time::interval(sampler.config.timings().cycle);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            biased;
            signal = &mut shutdown => {
                sampler.emit(SamplerEvent::Stopping { signal });
                sampler.close().await;
                return Ok(());
            }
            _ = ticks.tick() => {}
        }
        let tick = tokio::select! {
            biased;
            signal = &mut shutdown => Err(signal),
            result = sampler.tick() => Ok(result),
        };
        let result = match tick {
            Ok(result) => result,
            Err(signal) => {
                sampler.emit(SamplerEvent::Stopping { signal });
                sampler.abort().await;
                return Ok(());
            }
        };
        if let Err(error) = result {
            sampler.emit(SamplerEvent::Exit {
                code: error.code(),
                invariant: match &error {
                    SamplerError::SessionInvariant(name) => Some(*name),
                    _ => None,
                },
            });
            sampler.abort().await;
            return Err(error);
        }
    }
}

/// Individual journal statements have the verified 10 s statement timeout;
/// CP work is bounded to 2 s per feature. The 30 s watchdog bounds cumulative
/// reporting, including a blackholed journal response. Its Timeout follows
/// `handle`'s physical discard path: an unknown stream is never reused.
async fn quota_reporting<H: SamplerCycleHook>(
    hook: &H,
    publication: impl Future<Output = Result<(), SamplerError>>,
) -> Result<(), SamplerError> {
    let result = bounded("quota_reporting", STEP_BOUND, publication).await;
    if result.is_err() {
        hook.reporting_failed().await;
    }
    result
}

/// Leader-only state; dropped with the leadership.
struct Leading {
    state: SamplerState,
    ring: HorizonRing,
    planner: KeyPlanner,
    sizes: Option<KeySizes>,
    audit: Audit,
    /// Dropping it (any end of the leadership) resets its gauge to 0.
    cursor_lag: CursorLag,
    /// Dropping it resets the replay reading series to 0.
    _replay_reading: LeaderReading,
}

struct Sampler<H, S> {
    options: PgConnectOptions,
    config: SamplerConfig,
    hook: H,
    hooks: Hooks,
    sink: S,
    session: Option<PgConnection>,
    leading: Option<Leading>,
    free_source: Option<FreeSource>,
    failing: BTreeSet<&'static str>,
    /// Wait before the next startup recount after a failure.
    recount_backoff: Duration,
    recount_not_before: Option<Instant>,
    refusal: Arc<SessionRefusal>,
}

impl<H: SamplerCycleHook, S: FnMut(SamplerEvent)> Sampler<H, S> {
    fn new(
        options: PgConnectOptions,
        config: SamplerConfig,
        hook: H,
        hooks: Hooks,
        sink: S,
    ) -> Self {
        cursor_lag::publish_zero();
        super::replay_depth::publish_zero();
        Self {
            options,
            config,
            hook,
            hooks,
            sink,
            session: None,
            leading: None,
            free_source: None,
            failing: BTreeSet::new(),
            recount_backoff: RECOUNT_BACKOFF_MIN,
            recount_not_before: None,
            refusal: Arc::default(),
        }
    }

    fn with_refusal(self, refusal: Arc<SessionRefusal>) -> Self {
        Self { refusal, ..self }
    }

    fn emit(&mut self, event: SamplerEvent) {
        (self.sink)(event);
    }

    /// A failing step is reported once until the next committed cycle.
    fn failed(&mut self, error: &SamplerError) {
        if self.failing.insert(error.step()) {
            let event = SamplerEvent::StepFailed {
                step: error.step(),
                sqlstate: error.sqlstate(),
            };
            self.emit(event);
        }
    }

    /// Between ticks the session is idle: a protocol close keeps PostgreSQL
    /// from logging an unexpected EOF on every shutdown.
    async fn close(&mut self) {
        if self.leading.take().is_some() {
            self.hook.leadership_lost().await;
        }
        if let Some(session) = self.session.take() {
            close(session).await;
        }
    }

    /// A stopped or failed tick may have a statement or transaction in
    /// flight. Closing its socket aborts that transaction instead of reusing
    /// an unknown protocol state or waiting out the recount's ten minutes.
    async fn abort(&mut self) {
        drop(self.session.take());
        if self.leading.take().is_some() {
            self.hook.leadership_lost().await;
        }
    }

    /// Drops the session (and the lock with it) after an unknown state.
    async fn discard(&mut self, step: &'static str) {
        self.session = None;
        if self.leading.take().is_some() {
            self.hook.leadership_lost().await;
            self.emit(SamplerEvent::LeaderLost { step });
        }
    }

    async fn tick(&mut self) -> Result<(), SamplerError> {
        if self.session.is_none() {
            match connect(&self.options).await {
                Ok(session) => {
                    self.refusal.accepted();
                    self.session = Some(session);
                }
                Err(error @ SamplerError::SessionInvariant(_)) => return Err(error),
                Err(error) => {
                    self.failed(&error);
                    return Ok(());
                }
            }
        }
        if self.leading.is_none() && !self.follow().await {
            return Ok(());
        }
        let outcome = self.lead().await;
        match outcome {
            Ok(()) => Ok(()),
            Err(error) => self.handle(error).await,
        }
    }

    /// Follower: own heartbeat, then one lock attempt. True when now leading.
    async fn follow(&mut self) -> bool {
        let Some(session) = self.session.as_mut() else {
            return false;
        };
        let instance = self.config.instance_id().to_owned();
        let beat = bounded("heartbeat", STEP_BOUND, async {
            sql::heartbeat(session, &instance)
                .await
                .map_err(|error| SamplerError::database("heartbeat", &error))
        })
        .await;
        let locked = match beat {
            Ok(()) => try_lead(session).await,
            Err(error) => Err(error),
        };
        match locked {
            Ok(false) => false,
            Ok(true) => {
                self.hook.leadership_acquired().await;
                let timings = self.config.timings();
                self.leading = Some(Leading {
                    state: SamplerState::Recounting,
                    ring: HorizonRing::new(),
                    planner: KeyPlanner::new(timings.key_refresh, timings.closed_key_every),
                    sizes: None,
                    audit: Audit::new(timings.audit_every, self.config.audit(), Instant::now()),
                    cursor_lag: CursorLag::default(),
                    _replay_reading: LeaderReading::begin(),
                });
                self.emit(SamplerEvent::LeaderAcquired);
                true
            }
            Err(error) => {
                self.failed(&error);
                if error.discards_connection() {
                    self.discard(error.step()).await;
                }
                false
            }
        }
    }

    fn recount_waiting(&self) -> bool {
        let needs = self
            .leading
            .as_ref()
            .is_some_and(|leading| leading.state != SamplerState::Active);
        needs
            && self
                .recount_not_before
                .is_some_and(|until| Instant::now() <= until)
    }

    fn delay_recount(&mut self) {
        let delay = self.recount_backoff;
        self.recount_not_before = Some(Instant::now() + delay);
        self.recount_backoff = next_recount_backoff(delay);
    }

    /// Startup recount, once per leadership. A failure waits
    /// [`RECOUNT_BACKOFF_MIN`], doubling up to a minute, instead of scanning
    /// again on the next tick.
    async fn recount_now(&mut self) -> Result<(), SamplerError> {
        let mut initialized = false;
        let outcome = {
            let Some(session) = self.session.as_mut() else {
                return Ok(());
            };
            match prepare(session).await {
                Ok(flag) => {
                    initialized = flag;
                    recount(&self.options, session, &self.hooks).await
                }
                Err(error) => Err(error),
            }
        };
        match outcome {
            Ok(recounted) => {
                self.recount_backoff = RECOUNT_BACKOFF_MIN;
                self.recount_not_before = None;
                if initialized {
                    self.emit(SamplerEvent::CursorInitialized);
                }
                self.emit(SamplerEvent::RecountDone {
                    organizations: recounted.organizations,
                    direction: recounted.direction,
                });
                if let Some(leading) = self.leading.as_mut() {
                    leading.state = SamplerState::Active;
                }
                Ok(())
            }
            Err(error) => {
                self.delay_recount();
                Err(error)
            }
        }
    }

    async fn lead(&mut self) -> Result<(), SamplerError> {
        if self.recount_waiting() {
            self.beat().await;
            return Ok(());
        }
        if self
            .leading
            .as_ref()
            .is_some_and(|leading| leading.state != SamplerState::Active)
        {
            self.recount_now().await?;
        }
        let (Some(session), Some(leading)) = (self.session.as_mut(), self.leading.as_mut()) else {
            return Ok(());
        };
        let mut events = Vec::new();
        let now = Instant::now();
        let observed_at = bounded("clock", STEP_BOUND, async {
            sql::clock(session)
                .await
                .map_err(|error| SamplerError::database("clock", &error))
        })
        .await?;
        let key_step = bounded(
            "keys",
            STEP_BOUND,
            keys(
                session,
                &mut leading.planner,
                leading.sizes.as_ref(),
                observed_at,
                now,
            ),
        )
        .await;
        let key_failure = match key_step {
            Ok(outcome) => {
                if let Some(sizes) = outcome.sizes {
                    leading.sizes = Some(sizes);
                }
                outcome.count_error
            }
            Err(error) if error.discards_connection() => return Err(error),
            Err(error) => Some(error),
        };
        let key_bytes = leading
            .sizes
            .as_ref()
            .and_then(|sizes| sizes.publishable(now, self.config.timings().key_refresh));
        let cycle = Cycle {
            config: &self.config,
            hook: &self.hook,
            hooks: &self.hooks,
            key_bytes,
        };
        // A cycle cut by its limits is followed at once (each its own short
        // transaction and snapshot), so a backlog after a recount or a burst
        // drains within this tick instead of 20 000 rows per 5 s.
        let started = Instant::now();
        let mut cycles: u32 = 0;
        let mut db_size_error = None;
        let committed = loop {
            let committed =
                bounded("cycle", STEP_BOUND, cycle.run(session, &mut leading.ring)).await?;
            if committed.db_size_error.is_some() {
                db_size_error.clone_from(&committed.db_size_error);
            }
            cycles = cycles.saturating_add(1);
            if !catch_up(committed.truncated, started, Instant::now()) {
                break committed;
            }
        };
        if cycles > 1 {
            events.push(SamplerEvent::CatchUp {
                cycles,
                drained: !committed.truncated,
            });
        }
        // After the committed cycle: one single-row read per tick. A failure
        // is reported like a failed key or audit step and never stops the loop.
        let lag_failure =
            match cursor_lag::observe(session, &mut leading.cursor_lag, std::time::Instant::now())
                .await
            {
                Ok(()) => None,
                Err(error) if error.discards_connection() => return Err(error),
                Err(error) => Some(error),
            };
        quota_reporting(
            &self.hook,
            self.hook.published(session, self.config.instance_id()),
        )
        .await?;
        let audit = bounded(
            "audit",
            STEP_BOUND,
            leading
                .audit
                .step(session, committed.delta.observed_at, key_bytes, now),
        )
        .await;
        let audit_failure = match audit {
            Ok(found) => {
                events.extend(found);
                None
            }
            Err(error) if error.discards_connection() => return Err(error),
            Err(error) => Some(error),
        };
        for event in events {
            self.emit(event);
        }
        if self.free_source != Some(committed.free_source) {
            self.free_source = Some(committed.free_source);
            self.emit(SamplerEvent::FreeSource {
                source: committed.free_source,
            });
        }
        self.failing.clear();
        for error in [key_failure, audit_failure, db_size_error, lag_failure]
            .into_iter()
            .flatten()
        {
            self.failed(&error);
        }
        Ok(())
    }

    /// Leader failures: discard on an unknown state or a lost lock/CAS,
    /// otherwise report, keep the own heartbeat fresh and retry next tick.
    async fn handle(&mut self, error: SamplerError) -> Result<(), SamplerError> {
        match &error {
            SamplerError::SessionInvariant(_) | SamplerError::Config(_) => return Err(error),
            SamplerError::NotLeader | SamplerError::CasConflict => {
                if error == SamplerError::CasConflict {
                    self.emit(SamplerEvent::CasConflict);
                }
                self.discard(error.step()).await;
                return Ok(());
            }
            _ if error.discards_connection() => {
                self.failed(&error);
                self.discard(error.step()).await;
                return Ok(());
            }
            SamplerError::AwaitingSeed(reason) => {
                self.set_state(SamplerState::AwaitingSeed(*reason))
            }
            SamplerError::Recount(RecountError::ForeignEpoch) => {
                self.set_state(SamplerState::Closed)
            }
            _ => self.failed(&error),
        }
        self.beat().await;
        Ok(())
    }

    fn set_state(&mut self, state: SamplerState) {
        let Some(leading) = self.leading.as_mut() else {
            return;
        };
        if leading.state == state {
            return;
        }
        leading.state = state;
        match state {
            SamplerState::AwaitingSeed(reason) => self.emit(SamplerEvent::AwaitingSeed { reason }),
            SamplerState::Closed => self.emit(SamplerEvent::Closed),
            _ => {}
        }
    }

    /// The own heartbeat outside a cycle (the cycle did not commit).
    async fn beat(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let instance = self.config.instance_id().to_owned();
        let beat = bounded("heartbeat", STEP_BOUND, async {
            sql::heartbeat(session, &instance)
                .await
                .map_err(|error| SamplerError::database("heartbeat", &error))
        })
        .await;
        if let Err(error) = beat {
            self.failed(&error);
            if error.discards_connection() {
                self.discard(error.step()).await;
            }
        }
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use crate::budget_sampler::NoQuotaRows;
    use tokio::io::AsyncReadExt;
    #[tokio::test]
    async fn shutdown_interrupts_an_unfinished_connection_and_reports_stopping() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let port = listener.local_addr().expect("address").port();
        let (accepted, connected) = tokio::sync::oneshot::channel();
        let peer = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut startup = [0; 4];
            socket.read_exact(&mut startup).await.expect("startup");
            accepted.send(()).expect("signal");
            let mut rest = Vec::new();
            socket.read_to_end(&mut rest).await.expect("closed socket");
        });
        let options = format!("postgres://budget_sampler@127.0.0.1:{port}/journal?sslmode=disable")
            .parse::<PgConnectOptions>()
            .expect("options");
        let config =
            SamplerConfig::new("shutdown-handshake", Some("1099511627776")).expect("config");
        let mut events = Vec::new();
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            run(
                options,
                config,
                NoQuotaRows,
                Arc::default(),
                async {
                    connected.await.expect("connected");
                    "SIGTERM"
                },
                |event| events.push(event),
            ),
        )
        .await;
        assert!(matches!(result, Ok(Ok(()))), "{result:?}");
        assert!(matches!(
            events.last(),
            Some(SamplerEvent::Stopping { signal: "SIGTERM" })
        ));
        tokio::time::timeout(Duration::from_secs(1), peer)
            .await
            .expect("socket dropped")
            .expect("peer");
    }
}

#[cfg(test)]
mod reporting_tests {
    use super::super::{CycleDelta, HookError, NoQuotaRows};
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct Invalidating(Arc<AtomicBool>);
    impl SamplerCycleHook for Invalidating {
        async fn apply(
            &self,
            _connection: &mut PgConnection,
            _delta: &CycleDelta,
        ) -> Result<(), HookError> {
            Ok(())
        }
        async fn reporting_failed(&self) {
            self.0.store(true, Ordering::SeqCst);
        }
        async fn leadership_lost(&self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    struct InFlight(Arc<AtomicBool>);
    impl Drop for InFlight {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn journal_transport_failure_stops_mirror_and_audit_but_cp_failure_does_not() {
        use super::super::error::{ReportingError, tests::reporting_transport_errors};
        for failure in reporting_transport_errors() {
            let invalidated = Arc::new(AtomicBool::new(false));
            let hook = Invalidating(invalidated.clone());
            let mirror_read = AtomicBool::new(false);
            let audit_read = AtomicBool::new(false);
            let result = async {
                quota_reporting(&hook, async {
                    // The exact production journal-error boundary, before the
                    // next reporting query. This future finishes immediately.
                    super::super::anomaly::Detector::checked(Err(failure))?;
                    mirror_read.store(true, Ordering::SeqCst);
                    Ok(())
                })
                .await?;
                audit_read.store(true, Ordering::SeqCst);
                Ok::<(), SamplerError>(())
            }
            .await;
            assert!(
                result
                    .expect_err("fatal journal error must reach runner")
                    .discards_connection()
            );
            assert!(invalidated.load(Ordering::SeqCst));
            assert!(
                !mirror_read.load(Ordering::SeqCst) && !audit_read.load(Ordering::SeqCst),
                "unknown stream is never reused for the next stage"
            );
        }
        let invalidated = Arc::new(AtomicBool::new(false));
        let hook = Invalidating(invalidated.clone());
        let events = std::sync::Mutex::new(Vec::new());
        quota_reporting(&hook, async {
            let observed =
                super::super::anomaly::Detector::checked(Err(ReportingError::from("database")))?;
            events.lock().unwrap().extend(observed);
            Ok(())
        })
        .await
        .expect("CP failure is an event, not a leader failure");
        assert!(!invalidated.load(Ordering::SeqCst));
        assert!(matches!(
            events.lock().unwrap().as_slice(),
            [SamplerEvent::QuotaAnomalyFailed { reason: "database" }]
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_reporting_invalidates_state_and_requires_a_fresh_leader_session() {
        let invalidated = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        let hook = Invalidating(invalidated.clone());
        let pending = async {
            let _in_flight = InFlight(dropped.clone());
            std::future::pending::<Result<(), SamplerError>>().await
        };
        let error = quota_reporting(&hook, pending)
            .await
            .expect_err("blackholed reporting has a watchdog");
        assert_eq!(
            error,
            SamplerError::Timeout {
                step: "quota_reporting"
            }
        );
        assert!(
            invalidated.load(Ordering::SeqCst),
            "acknowledged mirror state is cleared after the aborted future releases its guard"
        );
        assert!(
            dropped.load(Ordering::SeqCst),
            "in-flight read future is dropped before invalidation"
        );
        assert!(
            error.discards_connection(),
            "never reuse a leader socket with unknown protocol state"
        );
        let config = SamplerConfig::new("reporting-timeout", Some("1099511627776")).unwrap();
        let timings = config.timings();
        let mut events = Vec::new();
        let mut sampler = Sampler::new(
            PgConnectOptions::new(),
            config,
            NoQuotaRows,
            Hooks::default(),
            |event| events.push(event),
        );
        sampler.leading = Some(Leading {
            state: SamplerState::Active,
            ring: HorizonRing::new(),
            planner: KeyPlanner::new(timings.key_refresh, timings.closed_key_every),
            sizes: None,
            audit: Audit::new(timings.audit_every, sampler.config.audit(), Instant::now()),
            cursor_lag: CursorLag::default(),
            _replay_reading: LeaderReading::begin(),
        });
        sampler
            .handle(error)
            .await
            .expect("timeout is recoverable by reconnecting");
        assert!(
            sampler.leading.is_none() && sampler.session.is_none(),
            "next tick must connect and acquire leadership anew"
        );
        drop(sampler);
        assert!(events.iter().any(|event| matches!(
            event,
            SamplerEvent::LeaderLost {
                step: "quota_reporting"
            }
        )));
    }
    #[tokio::test]
    async fn every_leadership_loss_path_invalidates_the_hook_before_reuse() {
        let recorder = crate::http::tests::recorder::CounterLog::default();
        let _local = metrics::set_default_local_recorder(&recorder);
        for path in ["close", "abort", "discard"] {
            let invalidated = Arc::new(AtomicBool::new(false));
            let config = SamplerConfig::new("loss-path", Some("1099511627776")).unwrap();
            let timings = config.timings();
            let mut sampler = Sampler::new(
                PgConnectOptions::new(),
                config,
                Invalidating(invalidated.clone()),
                Hooks::default(),
                |_| {},
            );
            sampler.leading = Some(Leading {
                state: SamplerState::Active,
                ring: HorizonRing::new(),
                planner: KeyPlanner::new(timings.key_refresh, timings.closed_key_every),
                sizes: None,
                audit: Audit::new(timings.audit_every, sampler.config.audit(), Instant::now()),
                cursor_lag: CursorLag::default(),
                _replay_reading: LeaderReading::begin(),
            });
            metrics::gauge!("budget_sampler_cursor_behind_seconds").set(400.0);
            match path {
                "close" => sampler.close().await,
                "abort" => sampler.abort().await,
                _ => sampler.discard("fixture_loss").await,
            }
            assert!(invalidated.load(Ordering::SeqCst), "{path}");
            assert!(sampler.leading.is_none() && sampler.session.is_none());
            assert_eq!(
                recorder.gauge("budget_sampler_cursor_behind_seconds"),
                Some(0.0),
                "{path}: the former leader reports 0"
            );
        }
    }
}
