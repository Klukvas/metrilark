//! The real `budget_sampler` loop inside the test process: actual LOGIN,
//! product SQL, `SamplerTestHooks` gates, a recording cycle hook and the
//! closed event lines it emits.
use crate::support::env;
use metrilark_ingestion::budget_sampler::{
    AuditThresholds, CYCLE_BYTES, CYCLE_ROWS, CycleDelta, HookError, SamplerConfig,
    SamplerCycleHook, SamplerError, SamplerEvent, SamplerTestHooks, SamplerTimings,
    run_with_test_hooks,
};
use metrilark_ingestion::journal_pg::Gate;
use sqlx::PgConnection;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// `volume_bytes` of the tests: 1 TiB, so the estimate never reads as low.
pub const VOLUME_BYTES: &str = "1099511627776";

/// Actual `budget_sampler` LOGIN of the fixture (trust authentication).
pub fn options() -> PgConnectOptions {
    login("budget_sampler")
}

pub fn login(role: &str) -> PgConnectOptions {
    let url = env("METRILARK_E3_ADMIN_URL").replacen("postgres@", &format!("{role}@"), 1);
    PgConnectOptions::from_str(&url)
        .expect("url")
        .ssl_mode(PgSslMode::Disable)
}

/// Short cycle and key refresh; one closed key hour per minute, hourly audit.
pub fn fast() -> SamplerTimings {
    SamplerTimings {
        cycle: Duration::from_millis(200),
        key_refresh: Duration::from_secs(1),
        closed_key_every: Duration::from_secs(60),
        audit_every: Duration::from_secs(3600),
    }
}

pub const PRODUCT_AUDIT: AuditThresholds = AuditThresholds {
    mismatch_permille: 200,
    min_compare_bytes: 1 << 30,
};

pub fn config(instance: &str) -> SamplerConfig {
    configured(instance, fast(), (CYCLE_ROWS, CYCLE_BYTES), PRODUCT_AUDIT)
}

pub fn configured(
    instance: &str,
    timings: SamplerTimings,
    (rows, bytes): (i64, i64),
    audit: AuditThresholds,
) -> SamplerConfig {
    SamplerConfig::new(instance, Some(VOLUME_BYTES))
        .expect("config")
        .with_test_overrides(timings, rows, bytes, audit)
        .expect("test overrides within product bounds")
}

/// The test's [`SamplerCycleHook`]: records every delta, can refuse (after a
/// write of its own, so the rollback is visible) and runs one-shot probes on
/// the leader's own transaction (savepoint per statement).
#[derive(Clone, Default)]
pub struct Recorder {
    pub refuse: Arc<AtomicBool>,
    pub deltas: Arc<Mutex<Vec<CycleDelta>>>,
    pub probes: Arc<Mutex<Option<Vec<&'static str>>>>,
    pub probed: Arc<Mutex<Vec<(&'static str, String)>>>,
}

impl Recorder {
    pub fn deltas(&self) -> Vec<CycleDelta> {
        self.deltas.lock().expect("deltas").clone()
    }

    pub fn probed(&self) -> Vec<(&'static str, String)> {
        self.probed.lock().expect("probed").clone()
    }

    async fn probe(&self, transaction: &mut PgConnection, statements: Vec<&'static str>) {
        for statement in statements {
            crate::support::exec(&mut *transaction, "SAVEPOINT e6_probe")
                .await
                .expect("savepoint");
            let outcome = match crate::support::exec(&mut *transaction, statement).await {
                Ok(()) => "ok".to_owned(),
                Err(error) => crate::support::sqlstate(&error),
            };
            crate::support::exec(
                &mut *transaction,
                "ROLLBACK TO SAVEPOINT e6_probe; RELEASE SAVEPOINT e6_probe",
            )
            .await
            .expect("rollback to savepoint");
            self.probed
                .lock()
                .expect("probed")
                .push((statement, outcome));
        }
    }
}

impl SamplerCycleHook for Recorder {
    async fn apply(
        &self,
        transaction: &mut PgConnection,
        delta: &CycleDelta,
    ) -> Result<(), HookError> {
        if self.refuse.load(Ordering::SeqCst) {
            sqlx::query("UPDATE journal.ingest_heartbeat SET seen_at = seen_at")
                .execute(&mut *transaction)
                .await
                .map_err(|error| HookError::database("e6_hook_write", &error))?;
            return Err(HookError {
                code: "e6_hook_refused",
                sqlstate: None,
            });
        }
        let pending = self.probes.lock().expect("probes").take();
        if let Some(statements) = pending {
            self.probe(transaction, statements).await;
        }
        self.deltas.lock().expect("deltas").push(*delta);
        Ok(())
    }
}

pub fn gate() -> Arc<Gate> {
    Arc::new(Gate::default())
}

/// Lets every later pass through (a gate otherwise holds each pass).
pub fn open(gate: &Gate) {
    for _ in 0..100_000 {
        gate.release();
    }
}

pub async fn entered(gate: &Gate, within: Duration) {
    tokio::time::timeout(within, gate.entered())
        .await
        .expect("gate entered in time");
}

pub type Events = Arc<Mutex<Vec<SamplerEvent>>>;

/// One running sampler task (one "ingestion instance").
pub struct Sampler {
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), SamplerError>>>,
    events: Events,
}

impl Sampler {
    pub fn start(config: SamplerConfig, hook: Recorder, hooks: SamplerTestHooks) -> Self {
        Self::start_with(options(), config, hook, hooks)
    }

    pub fn plain(instance: &str) -> Self {
        Self::start(
            config(instance),
            Recorder::default(),
            SamplerTestHooks::default(),
        )
    }

    pub fn start_with(
        options: PgConnectOptions,
        config: SamplerConfig,
        hook: Recorder,
        hooks: SamplerTestHooks,
    ) -> Self {
        let (stop, stopped) = oneshot::channel::<()>();
        let events = Events::default();
        let sink = Arc::clone(&events);
        let shutdown = async move {
            // A dropped sender also means "stop".
            let _ = stopped.await;
            "e6_stop"
        };
        let task = tokio::spawn(run_with_test_hooks(
            options,
            config,
            hook,
            hooks,
            shutdown,
            move |event| sink.lock().expect("events").push(event),
        ));
        Self {
            stop: Some(stop),
            task: Some(task),
            events,
        }
    }

    /// Graceful stop: the loop releases the lock and returns.
    pub async fn stop(mut self) -> Result<(), SamplerError> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let task = self.task.take().expect("running");
        tokio::time::timeout(Duration::from_secs(40), task)
            .await
            .expect("sampler stops")
            .expect("join")
    }

    /// The task is dropped mid-step (a process crash for the server: every
    /// socket of this instance closes, nothing is committed afterwards).
    pub async fn crash(mut self) {
        let task = self.task.take().expect("running");
        task.abort();
        let _ = task.await;
    }

    /// The loop ended on its own (fatal refusal).
    pub async fn exit(mut self, within: Duration) -> Result<(), SamplerError> {
        let task = self.task.take().expect("running");
        tokio::time::timeout(within, task)
            .await
            .expect("sampler exits")
            .expect("join")
    }

    pub fn event_log(&self) -> Events {
        self.events.clone()
    }

    pub fn events(&self) -> Vec<SamplerEvent> {
        self.events.lock().expect("events").clone()
    }

    pub fn count(&self, code: &str) -> usize {
        self.events().iter().filter(|e| e.code() == code).count()
    }

    pub async fn await_event(&self, code: &str, within: Duration) -> SamplerEvent {
        let deadline = Instant::now() + within;
        loop {
            if let Some(event) = self.events().into_iter().find(|e| e.code() == code) {
                return event;
            }
            assert!(
                Instant::now() < deadline,
                "sampler event {code} missing: {:?}",
                self.lines()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The catalog lines the process writes to stdout (4-08 S6).
    pub fn lines(&self) -> Vec<serde_json::Value> {
        let events = self.events();
        crate::task_log::logged(|| events.iter().for_each(SamplerEvent::log))
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}
