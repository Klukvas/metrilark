//! Worker-facing ledger job loop (3-03 S3) with the monthly expire (3-03 S7).

use std::time::Duration;

use sqlx::PgPool;
use tokio::task::JoinHandle;
use tracing::warn;

use crate::cycle::{CycleError, CycleOutcome, CyclePools};
use crate::expire::run_expire_loop;
use crate::series;

#[derive(Debug)]
pub struct LedgerJob {
    pub pools: CyclePools,
    pub interval: Duration,
}

/// Stops the expire task with the job, however `run` ends.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl LedgerJob {
    pub fn new(journal: PgPool, control: PgPool, interval: Duration) -> Self {
        Self {
            pools: CyclePools { journal, control },
            interval,
        }
    }

    pub async fn run<F>(&self, shutdown: F) -> Result<(), CycleError>
    where
        F: std::future::Future<Output = ()> + Send,
    {
        tokio::pin!(shutdown);
        series::init_ledger(chrono::Utc::now());
        // Expire deletes in bulk once a month; its own task keeps that off the
        // accounting tick. The body gates on pause and the last run itself.
        let _expire = AbortOnDrop(tokio::spawn(run_expire_loop(self.pools.control.clone())));
        let mut ticker = tokio::time::interval(self.interval);
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => return Ok(()),
                _ = ticker.tick() => {
                    let result = self.pools.run_once().await;
                    series::cycle_finished(&result, chrono::Utc::now());
                    match result {
                        Ok(CycleOutcome::Idle | CycleOutcome::CaughtUp | CycleOutcome::Applied) => {}
                        Err(CycleError::EpochMismatch) => {}
                        Err(error) => {
                            warn!(
                                target: "metrilark_metering::ledger",
                                code = "ledger_cycle_failed",
                                ?error,
                                "ledger cycle failed"
                            );
                        }
                    }
                },
            }
        }
    }
}
