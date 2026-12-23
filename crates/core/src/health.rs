//! Readiness: is every dependency this process actually uses reachable now?
//!
//! Liveness (`/healthz`) never calls dependencies, so a database outage makes
//! the process unready, not dead, and the orchestrator does not restart it.
//! A probe may vouch that its process still serves without the dependency for
//! a while; such a failure is reported `degraded` and does not make the
//! process unready.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use thiserror::Error;
use tokio::task::JoinSet;

pub type ProbeFuture<'a> = Pin<Box<dyn Future<Output = Result<(), ProbeError>> + Send + 'a>>;

/// A cheap round-trip to one dependency, such as `SELECT 1`.
pub trait Probe: Send + Sync + 'static {
    /// Stable name shown in the readiness report, such as `control_db`.
    fn name(&self) -> &'static str;
    fn check(&self) -> ProbeFuture<'_>;

    /// Asked only after `check` failed or timed out: whether the process
    /// still serves without the dependency for now (ingest's control plane
    /// inside its stale-if-error horizon, ADR-0001 §13). `true` reports the
    /// check as `degraded` and keeps the process ready; by default every
    /// failure is hard. Must be cheap and must not wait on I/O.
    fn serves_without(&self) -> bool {
        false
    }
}

/// Failure detail for logs. It is not returned over HTTP.
#[derive(Debug, Error)]
#[error("{0}")]
pub struct ProbeError(String);

impl ProbeError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Failed,
    TimedOut,
    /// The dependency failed, yet the process still serves from what it
    /// holds ([`Probe::serves_without`]): ready, but not healthy.
    Degraded,
}

impl CheckStatus {
    pub fn is_ready(self) -> bool {
        matches!(self, Self::Ok | Self::Degraded)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadinessReport {
    pub ready: bool,
    pub checks: BTreeMap<&'static str, CheckStatus>,
}

/// Runs all probes concurrently, each bounded by the same timeout.
#[derive(Clone)]
pub struct Readiness {
    probes: Arc<[Arc<dyn Probe>]>,
    timeout: Duration,
}

impl std::fmt::Debug for Readiness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<_> = self.probes.iter().map(|probe| probe.name()).collect();
        f.debug_struct("Readiness")
            .field("probes", &names)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl Readiness {
    pub fn new(probes: Vec<Arc<dyn Probe>>, timeout: Duration) -> Self {
        let mut names: Vec<_> = probes.iter().map(|probe| probe.name()).collect();
        names.sort_unstable();
        names.dedup();
        // Two probes with one name would collapse into one report entry.
        debug_assert_eq!(names.len(), probes.len(), "duplicate probe names");
        Self {
            probes: probes.into(),
            timeout,
        }
    }

    pub async fn check(&self) -> ReadinessReport {
        let mut tasks = JoinSet::new();
        for probe in self.probes.iter() {
            let probe = Arc::clone(probe);
            let timeout = self.timeout;
            tasks.spawn(async move {
                let outcome = tokio::time::timeout(timeout, probe.check()).await;
                let status = match classify(probe.name(), outcome) {
                    CheckStatus::Failed | CheckStatus::TimedOut if probe.serves_without() => {
                        CheckStatus::Degraded
                    }
                    status => status,
                };
                (probe.name(), status)
            });
        }

        let mut checks = BTreeMap::new();
        for probe in self.probes.iter() {
            // Pre-fill so a panicking probe still shows up as failed.
            checks.insert(probe.name(), CheckStatus::Failed);
        }
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok((name, status)) => {
                    checks.insert(name, status);
                }
                Err(error) => tracing::error!(%error, "readiness probe task failed"),
            }
        }

        let ready = checks.values().all(|status| status.is_ready());
        ReadinessReport { ready, checks }
    }
}

fn classify(
    name: &'static str,
    outcome: Result<Result<(), ProbeError>, tokio::time::error::Elapsed>,
) -> CheckStatus {
    match outcome {
        Ok(Ok(())) => CheckStatus::Ok,
        Ok(Err(error)) => {
            tracing::warn!(dependency = name, %error, "readiness probe failed");
            CheckStatus::Failed
        }
        Err(_) => {
            tracing::warn!(dependency = name, "readiness probe timed out");
            CheckStatus::TimedOut
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed {
        name: &'static str,
        delay: Duration,
        healthy: bool,
    }

    impl Probe for Fixed {
        fn name(&self) -> &'static str {
            self.name
        }

        fn check(&self) -> ProbeFuture<'_> {
            Box::pin(async move {
                tokio::time::sleep(self.delay).await;
                if self.healthy {
                    Ok(())
                } else {
                    Err(ProbeError::new("connection refused"))
                }
            })
        }
    }

    fn probe(name: &'static str, delay_ms: u64, healthy: bool) -> Arc<dyn Probe> {
        Arc::new(Fixed {
            name,
            delay: Duration::from_millis(delay_ms),
            healthy,
        })
    }

    #[tokio::test]
    async fn ready_when_every_probe_passes() {
        let readiness = Readiness::new(
            vec![probe("a", 0, true), probe("b", 0, true)],
            Duration::from_millis(500),
        );
        let report = readiness.check().await;
        assert!(report.ready);
        assert_eq!(report.checks["a"], CheckStatus::Ok);
        assert_eq!(report.checks["b"], CheckStatus::Ok);
    }

    #[tokio::test]
    async fn one_failure_makes_it_unready() {
        let readiness = Readiness::new(
            vec![probe("a", 0, true), probe("b", 0, false)],
            Duration::from_millis(500),
        );
        let report = readiness.check().await;
        assert!(!report.ready);
        assert_eq!(report.checks["b"], CheckStatus::Failed);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_probe_times_out_without_blocking_others() {
        let readiness = Readiness::new(
            vec![probe("fast", 0, true), probe("slow", 10_000, true)],
            Duration::from_millis(100),
        );
        let report = readiness.check().await;
        assert!(!report.ready);
        assert_eq!(report.checks["fast"], CheckStatus::Ok);
        assert_eq!(report.checks["slow"], CheckStatus::TimedOut);
    }

    struct Panicking;

    impl Probe for Panicking {
        fn name(&self) -> &'static str {
            "broken"
        }

        fn check(&self) -> ProbeFuture<'_> {
            Box::pin(async { panic!("probe bug") })
        }
    }

    #[tokio::test]
    async fn panicking_probe_is_reported_failed() {
        let readiness = Readiness::new(
            vec![probe("a", 0, true), Arc::new(Panicking)],
            Duration::from_millis(500),
        );
        let report = readiness.check().await;
        assert!(!report.ready);
        assert_eq!(report.checks["a"], CheckStatus::Ok);
        assert_eq!(report.checks["broken"], CheckStatus::Failed);
    }

    /// Fails or hangs, and vouches for its process as told.
    struct Holding {
        hangs: bool,
        serves: bool,
    }

    impl Probe for Holding {
        fn name(&self) -> &'static str {
            "held"
        }

        fn check(&self) -> ProbeFuture<'_> {
            Box::pin(async move {
                if self.hangs {
                    std::future::pending::<()>().await;
                }
                Err(ProbeError::new("connection refused"))
            })
        }

        fn serves_without(&self) -> bool {
            self.serves
        }
    }

    fn holding(hangs: bool, serves: bool) -> Arc<dyn Probe> {
        Arc::new(Holding { hangs, serves })
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_the_process_serves_without_is_degraded_and_ready() {
        for hangs in [false, true] {
            let readiness = Readiness::new(
                vec![probe("a", 0, true), holding(hangs, true)],
                Duration::from_millis(100),
            );
            let report = readiness.check().await;
            assert!(report.ready, "hangs: {hangs}");
            assert_eq!(report.checks["held"], CheckStatus::Degraded);
            assert_eq!(report.checks["a"], CheckStatus::Ok);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_nobody_vouches_for_stays_hard() {
        for (hangs, status) in [(false, CheckStatus::Failed), (true, CheckStatus::TimedOut)] {
            let readiness = Readiness::new(vec![holding(hangs, false)], Duration::from_millis(100));
            let report = readiness.check().await;
            assert!(!report.ready);
            assert_eq!(report.checks["held"], status);
        }
    }

    #[tokio::test]
    async fn a_degraded_check_does_not_hide_another_failure() {
        let readiness = Readiness::new(
            vec![probe("b", 0, false), holding(false, true)],
            Duration::from_millis(500),
        );
        let report = readiness.check().await;
        assert!(!report.ready);
        assert_eq!(report.checks["held"], CheckStatus::Degraded);
        assert_eq!(report.checks["b"], CheckStatus::Failed);
    }

    #[test]
    fn degraded_is_reported_by_its_own_name() {
        assert_eq!(
            serde_json::to_value(CheckStatus::Degraded).expect("json"),
            serde_json::json!("degraded")
        );
    }

    #[tokio::test]
    async fn no_probes_means_ready() {
        let readiness = Readiness::new(Vec::new(), Duration::from_millis(100));
        assert!(readiness.check().await.ready);
    }
}
