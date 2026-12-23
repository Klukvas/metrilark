//! E3 test hooks (feature `test-hooks` only): deterministic gates and a trace.
//! Production builds compile the no-op variant; no hook can change SQL.
use chrono::{DateTime, Utc};

#[cfg(feature = "test-hooks")]
pub use enabled::{AfterLocks, Gate, Step, TestHooks, Trace};

#[cfg(feature = "test-hooks")]
pub(crate) type Hooks = TestHooks;

#[cfg(not(feature = "test-hooks"))]
pub(crate) type Hooks = disabled::NoHooks;

/// Observations of one transaction, recorded only with `test-hooks`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Observed<'a> {
    Statement(&'static str),
    Setting(&'static str, &'a str),
    BackendPid(i32),
    ReceivedAt(DateTime<Utc>),
    /// The durability barrier was skipped under a published degradation.
    BarrierSkipped,
}

#[cfg(not(feature = "test-hooks"))]
mod disabled {
    use super::Observed;
    use chrono::{DateTime, Utc};

    #[derive(Clone, Debug, Default)]
    pub(crate) struct NoHooks;

    impl NoHooks {
        pub(crate) async fn after_locks(&self, _received_at: DateTime<Utc>) {}
        pub(crate) async fn before_commit(&self) {}
        pub(crate) async fn after_commit(&self) {}
        pub(crate) fn observe(&self, _observed: Observed<'_>) {}
        pub(crate) fn failure_before_begin(&self) -> Option<crate::journal_pg::EngineError> {
            None
        }
    }
}

#[cfg(feature = "test-hooks")]
mod enabled {
    use super::Observed;
    use chrono::{DateTime, Utc};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use tokio::sync::{Notify, Semaphore};

    /// One-shot rendezvous: the engine waits inside, the test releases it.
    #[derive(Debug)]
    pub struct Gate {
        entered: Notify,
        release: Semaphore,
    }

    impl Default for Gate {
        fn default() -> Self {
            Self {
                entered: Notify::new(),
                release: Semaphore::new(0),
            }
        }
    }

    impl Gate {
        pub async fn entered(&self) {
            self.entered.notified().await;
        }

        pub fn release(&self) {
            self.release.add_permits(1);
        }

        pub(crate) async fn pass(&self) {
            self.entered.notify_one();
            if let Ok(permit) = self.release.acquire().await {
                permit.forget();
            }
        }
    }

    /// One recorded step of the transaction, in execution order.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Step {
        Statement(&'static str),
        Setting(&'static str, String),
        BackendPid(i32),
        ReceivedAt(DateTime<Utc>),
        BarrierSkipped,
    }

    pub type Trace = Arc<Mutex<Vec<Step>>>;
    pub type AfterLocks =
        Arc<dyn Fn(DateTime<Utc>) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

    #[derive(Clone, Default)]
    pub struct TestHooks {
        /// Runs after `lock_keys` returned and before the lookup snapshot.
        pub after_locks: Option<AfterLocks>,
        pub before_commit: Option<Arc<Gate>>,
        pub after_commit: Option<Arc<Gate>>,
        pub trace: Option<Trace>,
        /// Returned by the engine before any I/O, as if the transaction had
        /// ended with it: lets adapter tests see the engine's own disposition.
        pub failure_before_begin: Option<crate::journal_pg::EngineError>,
    }

    impl std::fmt::Debug for TestHooks {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("TestHooks")
        }
    }

    impl TestHooks {
        pub(crate) async fn after_locks(&self, received_at: DateTime<Utc>) {
            if let Some(hook) = &self.after_locks {
                hook(received_at).await;
            }
        }

        pub(crate) async fn before_commit(&self) {
            if let Some(gate) = &self.before_commit {
                gate.pass().await;
            }
        }

        pub(crate) async fn after_commit(&self) {
            if let Some(gate) = &self.after_commit {
                gate.pass().await;
            }
        }

        pub(crate) fn failure_before_begin(&self) -> Option<crate::journal_pg::EngineError> {
            self.failure_before_begin.clone()
        }

        pub(crate) fn observe(&self, observed: Observed<'_>) {
            let Some(trace) = &self.trace else { return };
            let step = match observed {
                Observed::Statement(label) => Step::Statement(label),
                Observed::Setting(name, value) => Step::Setting(name, value.to_owned()),
                Observed::BackendPid(pid) => Step::BackendPid(pid),
                Observed::ReceivedAt(at) => Step::ReceivedAt(at),
                Observed::BarrierSkipped => Step::BarrierSkipped,
            };
            if let Ok(mut steps) = trace.lock() {
                steps.push(step);
            }
        }
    }
}
