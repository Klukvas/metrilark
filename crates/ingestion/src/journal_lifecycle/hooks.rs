//! Test gates of the round (feature `test-hooks` only): E5 holds a step at a
//! fixed point to crash or interrupt the lifecycle there. A production build
//! compiles an empty, inert type; no hook can change SQL or deadlines.
#[cfg(feature = "test-hooks")]
use std::{future::Future, pin::Pin, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookPoint {
    BeforeDetach(usize),
    /// Before the DROP transaction (after the native pre-DROP check).
    BeforeDrop,
    /// Inside the DROP transaction, after DROP, before COMMIT.
    BeforeDropCommit,
    /// After COMMIT returned, before the fence and `drop_committed`.
    AfterDropCommit,
    BeforeStandbyReadback,
    /// After the standby SQL witness, before the standby actor starts.
    BeforeStandbyActor,
}

#[cfg(feature = "test-hooks")]
pub type HookFn = Arc<dyn Fn(HookPoint) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

#[derive(Clone, Default)]
pub struct Hooks {
    #[cfg(feature = "test-hooks")]
    inner: Option<HookFn>,
}

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hooks")
    }
}

impl Hooks {
    #[cfg(feature = "test-hooks")]
    pub fn new(inner: HookFn) -> Self {
        Self { inner: Some(inner) }
    }

    pub async fn at(&self, point: HookPoint) {
        #[cfg(feature = "test-hooks")]
        if let Some(inner) = &self.inner {
            inner(point).await;
        }
        let _ = point;
    }
}
