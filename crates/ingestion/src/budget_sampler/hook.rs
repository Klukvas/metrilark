//! Extension point of the cycle transaction for 2-03 (2-01 S6, D1).
use super::error::HookError;
use super::events::SamplerEvent;
use super::types::CycleDelta;
use sqlx::PgConnection;
use std::future::Future;

/// Evidence from an actual committed read/apply cycle; callers cannot fabricate it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CyclePublication {
    pub(crate) origin: super::Origin,
    pub(crate) observed_at: chrono::DateTime<chrono::Utc>,
    pub(crate) xmax: u64,
    pub(crate) horizon: u64,
    pub(crate) truncated: bool,
}

impl CyclePublication {
    pub fn truncated(self) -> bool {
        self.truncated
    }
}

/// Runs inside the cycle transaction, after the counters, the cursor CAS and
/// the snapshot rows and before COMMIT, on the leader's own connection (its
/// session holds the leader lock). An error rolls the whole cycle back.
///
/// 2-03 implements the quota rows (`scope = 'quota'`, `window_count`), the
/// `quota_usage` retention and the seed logic here; S6 does neither.
pub trait SamplerCycleHook: Send + Sync {
    /// Leader-only control-plane preparation, outside any journal transaction.
    fn prepare(
        &self,
        _observed_at: chrono::DateTime<chrono::Utc>,
    ) -> impl Future<Output = Result<(), HookError>> + Send {
        async { Ok(()) }
    }

    fn apply(
        &self,
        transaction: &mut PgConnection,
        delta: &CycleDelta,
    ) -> impl Future<Output = Result<(), HookError>> + Send;

    /// Observe the actual completed snapshot after COMMIT, before catch-up.
    fn committed(&self, _publication: CyclePublication) -> impl Future<Output = ()> + Send {
        async {}
    }

    /// Leader-only best-effort CP work, strictly after the cycle COMMIT.
    fn published(
        &self,
        _connection: &mut PgConnection,
        _instance_id: &str,
    ) -> impl Future<Output = Result<(), super::SamplerError>> + Send {
        async { Ok(()) }
    }

    /// A newly acquired leader must resend its full current mirror image.
    fn leadership_acquired(&self) -> impl Future<Output = ()> + Send {
        async {}
    }

    /// Memory-only invalidation after leadership ends, including shutdown.
    fn leadership_lost(&self) -> impl Future<Output = ()> + Send {
        async {}
    }

    /// The reporting future was aborted. Memory-only invalidation; the runner
    /// physically discards the unknown leader connection before any more SQL.
    fn reporting_failed(&self) -> impl Future<Output = ()> + Send {
        async {}
    }

    /// Events the hook observed since the last call (a failed CP read in
    /// [`Self::prepare`] does not fail the cycle, but it must be seen).
    fn take_events(&self) -> Vec<SamplerEvent> {
        Vec::new()
    }
}

/// The S6 hook: writes nothing and claims nothing about quotas. The absence
/// of `scope = 'quota'` rows does **not** mean a zero window count: until
/// 2-03 a reader must treat missing quota rows as unknown, never as 0.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoQuotaRows;

impl SamplerCycleHook for NoQuotaRows {
    async fn apply(
        &self,
        _transaction: &mut PgConnection,
        _delta: &CycleDelta,
    ) -> Result<(), HookError> {
        Ok(())
    }
}
