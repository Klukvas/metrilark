//! Ingest's `control_db` readiness follows the control-plane cache horizon
//! (ADR-0001 §13, addendum of 2026-12-21).
//!
//! The direct probe (`SELECT 1`) decides while the control plane answers.
//! When it fails or hangs, ingest still serves public identifiers and plans
//! from its caches for up to [`STALE_IF_ERROR_TTL`] from the send of the
//! newest successful load, so the check is `degraded` and the process stays
//! ready until that horizon. A process that never loaded a record holds
//! nothing to serve: on a cold start the failure stays hard, or an empty
//! instance would draw traffic only to answer 503 to every key.
//!
//! API and worker keep the plain hard probe: they need the control plane for
//! every request.
//!
//! [`STALE_IF_ERROR_TTL`]: metrilark_ingestion::http::STALE_IF_ERROR_TTL
use metrilark_core::health::{Probe, ProbeFuture};
use metrilark_ingestion::pg_control::{LastLoad, within_stale_horizon};
use std::sync::Arc;
use std::time::Duration;

/// Where the age of the newest successful load comes from.
pub trait LoadAge: Send + Sync + 'static {
    fn age(&self) -> Option<Duration>;
}

impl LoadAge for LastLoad {
    fn age(&self) -> Option<Duration> {
        LastLoad::age(self)
    }
}

pub struct ControlPlaneProbe {
    direct: Arc<dyn Probe>,
    last_load: Arc<dyn LoadAge>,
}

impl std::fmt::Debug for ControlPlaneProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlPlaneProbe")
            .field("name", &self.direct.name())
            .finish_non_exhaustive()
    }
}

impl ControlPlaneProbe {
    pub fn new(direct: Arc<dyn Probe>, last_load: Arc<dyn LoadAge>) -> Self {
        Self { direct, last_load }
    }
}

impl Probe for ControlPlaneProbe {
    fn name(&self) -> &'static str {
        self.direct.name()
    }

    fn check(&self) -> ProbeFuture<'_> {
        self.direct.check()
    }

    fn serves_without(&self) -> bool {
        let age = self.last_load.age();
        let serves = within_stale_horizon(age);
        if let (true, Some(age)) = (serves, age) {
            // `duration_ms`: time since the send of the newest record load,
            // an allowlisted number; how long the caches have gone unrefreshed.
            tracing::warn!(
                dependency = self.direct.name(),
                duration_ms = u64::try_from(age.as_millis()).unwrap_or(u64::MAX),
                "control plane unreachable, serving cached records"
            );
        }
        serves
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_core::health::{CheckStatus, ProbeError, Readiness, ReadinessReport};
    use metrilark_ingestion::http::STALE_IF_ERROR_TTL;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU8, Ordering};

    const UP: u8 = 0;
    const DOWN: u8 = 1;
    const HANGING: u8 = 2;

    /// The control database as `SELECT 1` finds it.
    #[derive(Default)]
    struct Database(AtomicU8);

    impl Probe for Database {
        fn name(&self) -> &'static str {
            "control_db"
        }

        fn check(&self) -> ProbeFuture<'_> {
            Box::pin(async move {
                match self.0.load(Ordering::SeqCst) {
                    UP => Ok(()),
                    DOWN => Err(ProbeError::new("connection refused")),
                    _ => std::future::pending().await,
                }
            })
        }
    }

    #[derive(Default)]
    struct Age(Mutex<Option<Duration>>);

    impl LoadAge for Age {
        fn age(&self) -> Option<Duration> {
            *self.0.lock().expect("age")
        }
    }

    struct Rig {
        database: Arc<Database>,
        age: Arc<Age>,
        readiness: Readiness,
    }

    impl Rig {
        fn new() -> Self {
            let database = Arc::new(Database::default());
            let age = Arc::new(Age::default());
            let probe = ControlPlaneProbe::new(database.clone(), age.clone());
            let readiness = Readiness::new(vec![Arc::new(probe)], Duration::from_millis(100));
            Self {
                database,
                age,
                readiness,
            }
        }

        fn database(&self, state: u8) {
            self.database.0.store(state, Ordering::SeqCst);
        }

        fn last_load(&self, age: Option<Duration>) {
            *self.age.0.lock().expect("age") = age;
        }

        async fn report(&self) -> (bool, CheckStatus) {
            let ReadinessReport { ready, checks } = self.readiness.check().await;
            (ready, checks["control_db"])
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_cold_process_with_the_control_plane_down_is_unready() {
        let rig = Rig::new();
        rig.database(DOWN);
        assert_eq!(rig.report().await, (false, CheckStatus::Failed));
        rig.database(HANGING);
        assert_eq!(rig.report().await, (false, CheckStatus::TimedOut));
    }

    #[tokio::test(start_paused = true)]
    async fn a_reachable_control_plane_is_ok_with_or_without_a_load() {
        let rig = Rig::new();
        assert_eq!(rig.report().await, (true, CheckStatus::Ok));
        rig.last_load(Some(STALE_IF_ERROR_TTL * 10));
        assert_eq!(rig.report().await, (true, CheckStatus::Ok));
    }

    #[tokio::test(start_paused = true)]
    async fn a_warm_process_stays_ready_degraded_while_the_control_plane_is_down() {
        let rig = Rig::new();
        rig.last_load(Some(Duration::from_secs(1)));
        for state in [DOWN, HANGING] {
            rig.database(state);
            assert_eq!(rig.report().await, (true, CheckStatus::Degraded));
        }
        rig.last_load(Some(STALE_IF_ERROR_TTL - Duration::from_millis(1)));
        assert_eq!(rig.report().await, (true, CheckStatus::Degraded));
    }

    #[tokio::test(start_paused = true)]
    async fn past_the_horizon_the_failure_is_hard_again() {
        let rig = Rig::new();
        rig.database(DOWN);
        rig.last_load(Some(STALE_IF_ERROR_TTL));
        assert_eq!(rig.report().await, (false, CheckStatus::Failed));
        rig.database(HANGING);
        assert_eq!(rig.report().await, (false, CheckStatus::TimedOut));
    }

    #[tokio::test(start_paused = true)]
    async fn a_control_plane_that_comes_back_is_ok_again() {
        let rig = Rig::new();
        rig.last_load(Some(Duration::from_secs(30)));
        rig.database(DOWN);
        assert_eq!(rig.report().await, (true, CheckStatus::Degraded));
        rig.database(UP);
        assert_eq!(rig.report().await, (true, CheckStatus::Ok));
    }

    /// The adapter's own record of loads, as `main` wires it: nothing loaded
    /// yet, so a control plane that is down keeps the process unready.
    #[tokio::test(start_paused = true)]
    async fn the_adapter_record_of_a_cold_process_is_unready() {
        let database = Arc::new(Database::default());
        database.0.store(DOWN, Ordering::SeqCst);
        let probe = ControlPlaneProbe::new(database, Arc::new(LastLoad::default()));
        let readiness = Readiness::new(vec![Arc::new(probe)], Duration::from_millis(100));
        let report = readiness.check().await;
        assert!(!report.ready);
        assert_eq!(report.checks["control_db"], CheckStatus::Failed);
    }
}
