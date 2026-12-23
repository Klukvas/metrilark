use super::events::RuntimeEvent;
use super::shutdown;
use super::state::{TaskState, cleanup_due};
use super::{Sink, TaskEvent, emit};
use crate::journal_cleanup::{Cleaner, CleanupError, CleanupEvent};
use crate::journal_lifecycle::{
    ActorFuture, Lifecycle, LifecycleError, LifecycleEvent, LifecyclePools, LifecycleTimings, Node,
    ReadbackActor, Roles,
};
use crate::journal_readback::ActorPhase;
use sqlx::PgPool;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, MissedTickBehavior};
use uuid::Uuid;

pub enum Rounds {
    Enabled {
        primary: Arc<dyn ReadbackActor>,
        standby: Arc<dyn ReadbackActor>,
    },
    ForwardOnly,
}

#[derive(Debug)]
pub struct Maintenance {
    pub cleanup: PgPool,
    pub lifecycle: LifecyclePools,
    pub rounds: Rounds,
    pub timings: LifecycleTimings,
}

impl std::fmt::Debug for Rounds {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Enabled { .. } => "Enabled",
            Self::ForwardOnly => "ForwardOnly",
        })
    }
}

struct DisabledActor;
impl ReadbackActor for DisabledActor {
    fn run(
        &self,
        _node: Node,
        _operation_id: Uuid,
        _phase: ActorPhase,
        _timeout: Duration,
    ) -> ActorFuture<'_> {
        Box::pin(async { Err("actor_disabled") })
    }
}

pub(super) async fn run<F>(parts: Maintenance, shutdown: F, sink: Sink) -> Result<(), ()>
where
    F: Future<Output = &'static str> + Send,
{
    run_with_anchors(parts, shutdown, sink, Vec::new()).await
}

pub(super) async fn run_with_anchors<F>(
    parts: Maintenance,
    shutdown: F,
    sink: Sink,
    anchors: Vec<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>)>,
) -> Result<(), ()>
where
    F: Future<Output = &'static str> + Send,
{
    publish_zero_success_series();
    let forward_only = matches!(parts.rounds, Rounds::ForwardOnly);
    let pools = parts.lifecycle.clone();
    let margins = TickMargins::default();
    let mut lifecycle = lifecycle(
        parts.lifecycle,
        parts.timings,
        parts.rounds,
        sink.clone(),
        margins.clone(),
    );
    #[cfg(feature = "test-hooks")]
    for (hour, at) in anchors {
        lifecycle.anchor_due(hour, at);
    }
    #[cfg(not(feature = "test-hooks"))]
    debug_assert!(anchors.is_empty());
    let cleaner = Cleaner::new(parts.cleanup.clone());
    shutdown::interrupt(
        drive(
            &cleaner,
            &mut lifecycle,
            forward_only,
            parts.timings.tick,
            &sink,
            &margins,
        ),
        shutdown,
        || shutdown::mark_closed(&pools, &parts.cleanup),
    )
    .await;
    RuntimeEvent::Stopping.emit(&sink);
    shutdown::finish(lifecycle, &pools, &parts.cleanup, &sink).await;
    metrics::gauge!("journal_task_leader", "task" => "journal_lifecycle").set(0.0);
    Ok(())
}

fn lifecycle(
    pools: LifecyclePools,
    timings: LifecycleTimings,
    rounds: Rounds,
    sink: Sink,
    margins: TickMargins,
) -> Lifecycle {
    let (primary, standby): (Arc<dyn ReadbackActor>, Arc<dyn ReadbackActor>) = match rounds {
        Rounds::Enabled { primary, standby } => (primary, standby),
        Rounds::ForwardOnly => (Arc::new(DisabledActor), Arc::new(DisabledActor)),
    };
    let lifecycle_sink = sink.clone();
    Lifecycle::new(
        pools,
        timings,
        primary,
        standby,
        Box::new(move |event| {
            margins.receive(event, &lifecycle_sink);
        }),
    )
}

#[derive(Clone, Default)]
struct TickMargins(Arc<std::sync::Mutex<Vec<LifecycleEvent>>>);
impl TickMargins {
    fn receive(&self, event: LifecycleEvent, sink: &Sink) {
        if matches!(event, LifecycleEvent::PartitionMarginLow { .. }) {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(event);
        } else {
            emit(sink, TaskEvent::Lifecycle(&event));
        }
    }
    fn complete(&self, success: bool, sink: &Sink) {
        let pending = std::mem::take(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        // A failed pass cannot establish that its catalogue view is complete.
        if success {
            for event in pending {
                emit(sink, TaskEvent::Lifecycle(&event));
            }
        }
    }
}

async fn drive(
    cleaner: &Cleaner,
    lifecycle: &mut Lifecycle,
    forward_only: bool,
    tick: Duration,
    sink: &Sink,
    margins: &TickMargins,
) {
    let cleanup = CleanupPass {
        cleaner,
        sink,
        state: TaskState::default(),
        last: None,
    };
    let lifecycle = LifecyclePass {
        lifecycle,
        forward_only,
        sink,
        margins,
        state: TaskState::default(),
    };
    side_by_side(tick, cleanup, lifecycle).await;
}

/// One task of the `journal_maint` job, run once per tick.
trait Pass {
    fn pass(&mut self) -> impl Future<Output = ()> + Send;
}

/// Cleanup and lifecycle side by side, each on its own ticks: a cleanup
/// DETACH may wait up to 11 min, and a due pair must not wait behind it
/// (ADR-0001: a long DETACH never holds the lifecycle). Since 2-31 the
/// readback audit accepts the leaf a cleanup leaves detached, so the two no
/// longer have to take turns.
async fn side_by_side(tick: Duration, cleanup: impl Pass, lifecycle: impl Pass) {
    tokio::join!(every(tick, cleanup), every(tick, lifecycle));
}

async fn every(tick: Duration, mut task: impl Pass) {
    let mut ticks = tokio::time::interval(tick);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        task.pass().await;
    }
}

struct CleanupPass<'a> {
    cleaner: &'a Cleaner,
    sink: &'a Sink,
    state: TaskState,
    last: Option<Instant>,
}

impl Pass for CleanupPass<'_> {
    async fn pass(&mut self) {
        if cleanup_due(self.last, Instant::now()) {
            self.last = Some(Instant::now());
            cleanup_step(self.cleaner, self.sink, &mut self.state).await;
        }
    }
}

struct LifecyclePass<'a> {
    lifecycle: &'a mut Lifecycle,
    forward_only: bool,
    sink: &'a Sink,
    margins: &'a TickMargins,
    state: TaskState,
}

impl Pass for LifecyclePass<'_> {
    async fn pass(&mut self) {
        let roles = if self.forward_only {
            Roles::default()
        } else {
            self.lifecycle.roles_here().await
        };
        let result = if self.forward_only {
            self.lifecycle.tick_forward_only().await
        } else if roles.primary {
            self.lifecycle.tick().await
        } else {
            // The host of the active slot leads; this one follows.
            Err(LifecycleError::NotLeader)
        };
        self.margins.complete(result.is_ok(), self.sink);
        lifecycle_result(
            result.map(|_| ()),
            self.lifecycle,
            self.sink,
            &mut self.state,
        )
        .await;
        // A host with both slots confirms the standby inside its own tick.
        if roles.standby && !roles.primary {
            standby_role(self.lifecycle).await;
        }
    }
}

/// The standby role after the pass (4-07 S19b); its round errors are
/// events of the lifecycle already, a shared one is one more.
async fn standby_role(lifecycle: &mut Lifecycle) {
    if let Err(error) = lifecycle.tick_standby().await {
        let sqlstate = match error {
            LifecycleError::Sql { sqlstate, .. } => sqlstate,
            _ => None,
        };
        lifecycle.emit_step_failed("standby_role", sqlstate);
    }
}

async fn cleanup_step(cleaner: &Cleaner, sink: &Sink, state: &mut TaskState) {
    match cleaner.tick().await {
        Ok(events) => {
            let mut pause_age = 0.0;
            for event in events {
                if let CleanupEvent::PauseAged { age_seconds }
                | CleanupEvent::PausePage { age_seconds } = &event
                {
                    pause_age = *age_seconds as f64;
                }
                emit(sink, TaskEvent::Cleanup(&event));
            }
            metrics::gauge!("journal_maint_pause_age_seconds").set(pause_age);
            success("journal_cleanup", state);
        }
        Err(CleanupError::NotLeader) => follower("journal_cleanup", sink, state),
        Err(CleanupError::Sql { context, source }) => failed(
            "journal_cleanup",
            context,
            source
                .as_database_error()
                .and_then(|error| error.code())
                .map(|code| code.into_owned()),
            sink,
            state,
        ),
    }
}

async fn lifecycle_result(
    result: Result<(), LifecycleError>,
    lifecycle: &Lifecycle,
    sink: &Sink,
    state: &mut TaskState,
) {
    let confirmation = if matches!(
        &result,
        Err(LifecycleError::Sql { .. } | LifecycleError::Export(_))
    ) {
        lifecycle.owns_leader().await
    } else {
        Ok(false)
    };
    let leader = match confirmed_leader(&result, confirmation) {
        Ok(leader) => leader,
        Err(LifecycleError::Sql { step, sqlstate }) => {
            // Zero means ownership could not be confirmed; report that failure.
            failed("journal_lifecycle", step, sqlstate, sink, state);
            false
        }
        Err(error) => {
            failed("journal_lifecycle", "leader_ownership", None, sink, state);
            debug_assert!(matches!(error, LifecycleError::Sql { .. }));
            false
        }
    };
    match result {
        Ok(()) => success("journal_lifecycle", state),
        Err(LifecycleError::NotLeader) => follower("journal_lifecycle", sink, state),
        Err(LifecycleError::NotActive) => {
            failed("journal_lifecycle", "journal_not_active", None, sink, state)
        }
        Err(LifecycleError::Sql { step, sqlstate }) => {
            failed("journal_lifecycle", step, sqlstate, sink, state)
        }
        Err(LifecycleError::Export(step)) => failed("journal_lifecycle", step, None, sink, state),
    }
    metrics::gauge!("journal_task_leader", "task" => "journal_lifecycle").set(if leader {
        1.0
    } else {
        0.0
    });
}

fn confirmed_leader(
    result: &Result<(), LifecycleError>,
    confirmation: Result<bool, LifecycleError>,
) -> Result<bool, LifecycleError> {
    match result {
        Ok(()) | Err(LifecycleError::NotActive) => Ok(true),
        Err(LifecycleError::NotLeader) => Ok(false),
        Err(_) => confirmation,
    }
}

/// Both task series exist from the start with value 0 (4-08 D-6): an alert
/// that checks age sees a task that never succeeded, which an absent series
/// would hide.
fn publish_zero_success_series() {
    for task in MAINTENANCE_TASKS {
        metrics::gauge!("journal_task_last_success_timestamp_seconds", "task" => task).set(0.0);
    }
}

const MAINTENANCE_TASKS: [&str; 2] = ["journal_cleanup", "journal_lifecycle"];

fn success(task: &'static str, state: &mut TaskState) {
    metrics::gauge!("journal_task_last_success_timestamp_seconds", "task" => task)
        .set(chrono::Utc::now().timestamp() as f64);
    state.success();
}

fn reset_leader(task: &'static str) {
    if task == "journal_lifecycle" {
        metrics::gauge!("journal_task_leader", "task" => "journal_lifecycle").set(0.0);
    }
}

fn follower(task: &'static str, sink: &Sink, state: &mut TaskState) {
    reset_leader(task);
    if let Some(seconds) = state.follower(Instant::now()) {
        RuntimeEvent::NotLeader { task, seconds }.emit(sink);
    }
}

fn failed(
    task: &'static str,
    step: &'static str,
    sqlstate: Option<String>,
    sink: &Sink,
    state: &mut TaskState,
) {
    reset_leader(task);
    if state.failure() {
        RuntimeEvent::StepFailed {
            task,
            step,
            sqlstate,
        }
        .emit(sink);
    }
}

#[cfg(test)]
mod tests {
    use super::confirmed_leader;
    use crate::journal_lifecycle::LifecycleError;

    #[test]
    fn ownership_is_confirmed_instead_of_inferred_from_sqlstate() {
        // RowNotFound's reduced form (verified in lifecycle SQL tests).
        let missing = LifecycleError::Sql {
            step: "meta",
            sqlstate: None,
        };
        assert_eq!(confirmed_leader(&Err(missing), Ok(true)), Ok(true));
        for sqlstate in ["23505", "57P01", "25P04", "08006"] {
            // Even a SQLSTATE is not evidence: the actual session decides.
            for held in [false, true] {
                let error = LifecycleError::Sql {
                    step: "meta",
                    sqlstate: Some(sqlstate.into()),
                };
                assert_eq!(confirmed_leader(&Err(error), Ok(held)), Ok(held));
            }
        }
        let io = LifecycleError::sql("meta")(
            std::io::Error::from(std::io::ErrorKind::ConnectionReset).into(),
        );
        assert_eq!(confirmed_leader(&Err(io), Ok(false)), Ok(false));
        assert_eq!(
            confirmed_leader(&Err(LifecycleError::NotLeader), Ok(true)),
            Ok(false)
        );
        assert_eq!(
            confirmed_leader(&Err(LifecycleError::NotActive), Ok(false)),
            Ok(true)
        );
        let failure = LifecycleError::Sql {
            step: "leader_ownership",
            sqlstate: None,
        };
        let original = LifecycleError::Sql {
            step: "meta",
            sqlstate: None,
        };
        assert!(matches!(
            confirmed_leader(&Err(original), Err(failure)),
            Err(LifecycleError::Sql {
                step: "leader_ownership",
                sqlstate: None
            })
        ));
    }
}

#[cfg(test)]
mod health_tests {
    use super::*;
    use crate::http::tests::recorder::CounterLog;

    #[test]
    fn success_series_exist_at_zero_before_any_success() {
        let recorder = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&recorder);
        publish_zero_success_series();
        assert_eq!(
            recorder.gauge("journal_task_last_success_timestamp_seconds"),
            Some(0.0)
        );
    }

    #[test]
    fn failures_log_once_per_series_and_success_is_absent_until_real_success() {
        let recorder = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&recorder);
        let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = lines.clone();
        let sink: Sink = Arc::new(std::sync::Mutex::new(Box::new(
            move |event: TaskEvent<'_>| seen.lock().expect("lines").push(event.code()),
        )));
        let mut state = TaskState::default();
        for _ in 0..3 {
            failed("journal_cleanup", "tick", None, &sink, &mut state);
        }
        assert_eq!(lines.lock().expect("lines").len(), 1);
        assert_eq!(
            recorder.gauge("journal_task_last_success_timestamp_seconds"),
            None
        );
        follower("journal_cleanup", &sink, &mut state);
        failed("journal_cleanup", "tick", None, &sink, &mut state);
        assert_eq!(lines.lock().expect("lines").len(), 1);
        success("journal_cleanup", &mut state);
        assert!(
            recorder
                .gauge("journal_task_last_success_timestamp_seconds")
                .expect("success")
                > 0.0
        );
        failed("journal_cleanup", "tick", None, &sink, &mut state);
        assert_eq!(lines.lock().expect("lines").len(), 2);
        assert_eq!(
            recorder.total(
                "journal_task_events_total",
                &[
                    ("task", "journal_runtime"),
                    ("event", "journal_runtime_step_failed"),
                    ("level", "error")
                ]
            ),
            2,
            "{}",
            recorder.text()
        );
    }
}

#[cfg(test)]
mod side_by_side_tests {
    use super::{Pass, side_by_side};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// A cleanup pass stuck in its DETACH wait.
    struct Stuck;
    impl Pass for Stuck {
        async fn pass(&mut self) {
            std::future::pending::<()>().await;
        }
    }

    struct Counted(Arc<AtomicUsize>);
    impl Pass for Counted {
        async fn pass(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stuck_cleanup_never_holds_the_lifecycle_passes() {
        let tick = Duration::from_secs(1);
        let passes = Arc::new(AtomicUsize::new(0));
        let both = side_by_side(tick, Stuck, Counted(passes.clone()));
        let ran = tokio::time::timeout(tick * 10, both).await;
        assert!(ran.is_err(), "both loops run until the job stops");
        // One pass per tick from 0 s on, none held by the stuck cleanup.
        assert!(passes.load(Ordering::SeqCst) >= 10);
    }
}

#[cfg(test)]
mod margin_tests {
    use super::*;
    #[test]
    fn partition_margin_is_published_only_after_its_tick_succeeds() {
        let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = lines.clone();
        let sink: Sink = Arc::new(std::sync::Mutex::new(Box::new(
            move |event: TaskEvent<'_>| seen.lock().expect("lines").push(event.code()),
        )));
        let margins = TickMargins::default();
        let event = || LifecycleEvent::PartitionMarginLow {
            parent: "event",
            margin_minutes: 7,
        };
        margins.receive(event(), &sink);
        assert!(lines.lock().expect("lines").is_empty());
        margins.complete(false, &sink);
        margins.complete(true, &sink);
        assert!(lines.lock().expect("lines").is_empty());
        margins.receive(event(), &sink);
        margins.complete(true, &sink);
        assert_eq!(lines.lock().expect("lines").len(), 1);
        margins.complete(true, &sink);
        assert_eq!(lines.lock().expect("lines").len(), 1);
    }
}
