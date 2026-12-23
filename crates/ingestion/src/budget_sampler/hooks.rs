//! E6 test hooks (feature `test-hooks` only): gates at fixed points of the
//! cycle and the recount, and a trace of steps. Production builds compile the
//! no-op variant; no hook can change SQL, a value or the order of statements.

#[cfg(feature = "test-hooks")]
pub use enabled::SamplerTestHooks;

#[cfg(feature = "test-hooks")]
pub(crate) type Hooks = SamplerTestHooks;

#[cfg(not(feature = "test-hooks"))]
pub(crate) type Hooks = disabled::NoHooks;

#[cfg(not(feature = "test-hooks"))]
mod disabled {
    #[derive(Clone, Debug, Default)]
    pub(crate) struct NoHooks;

    impl NoHooks {
        pub(crate) async fn after_snapshot(&self) {}
        pub(crate) async fn before_commit(&self) {}
        pub(crate) async fn during_recount(&self) {}
        pub(crate) fn observe(&self, _step: &'static str) {}
    }
}

#[cfg(feature = "test-hooks")]
mod enabled {
    use crate::journal_pg::Gate;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    pub struct SamplerTestHooks {
        /// After the read snapshot committed, before the write transaction.
        pub after_snapshot: Option<Arc<Gate>>,
        /// Inside the write transaction, after the hook, before COMMIT.
        pub before_commit: Option<Arc<Gate>>,
        /// Inside the recount snapshot (REPEATABLE READ, 10 min session).
        pub during_recount: Option<Arc<Gate>>,
        /// Static step names in execution order.
        pub trace: Option<Arc<Mutex<Vec<&'static str>>>>,
    }

    impl std::fmt::Debug for SamplerTestHooks {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("SamplerTestHooks")
        }
    }

    impl SamplerTestHooks {
        pub(crate) async fn after_snapshot(&self) {
            if let Some(gate) = &self.after_snapshot {
                gate.pass().await;
            }
        }

        pub(crate) async fn before_commit(&self) {
            if let Some(gate) = &self.before_commit {
                gate.pass().await;
            }
        }

        pub(crate) async fn during_recount(&self) {
            if let Some(gate) = &self.during_recount {
                gate.pass().await;
            }
        }

        pub(crate) fn observe(&self, step: &'static str) {
            if let Some(trace) = &self.trace
                && let Ok(mut steps) = trace.lock()
            {
                steps.push(step);
            }
        }
    }
}
