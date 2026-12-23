//! The daily `ledger/` archive and its monthly lock extension (4-07 S9,
//! ADR-0008 п. 7). Off unless `ledger_archive.enabled`; the writer reads as
//! `ledger_writer`. `ledger_archive_min_lock_seconds` goes to `/metrics`
//! after every lock run (the alert rule is 4-08), and
//! `ledger_archive_lock_last_success_timestamp_seconds` marks the run itself:
//! a failed monthly extension leaves the lock gauge at its last value, so
//! only the run's age shows that the extension stopped (4-08 S10b).
use chrono::{DateTime, Utc};
use metrilark_core::config::Settings;
use metrilark_metering::archive::{
    ArchiveStore, LedgerArchiveWriter, LockPolicy, LockReport, extend_locks,
};
use metrilark_server::service;
use metrilark_storage::ledger_archive::{S3LedgerArchive, lock_policy};
use sqlx::PgPool;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A finished day is archived within an hour of becoming due.
const TICK: Duration = Duration::from_secs(60 * 60);
/// The lock extension runs at start and then monthly.
const LOCK_EVERY: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub const MIN_LOCK_GAUGE: &str = "ledger_archive_min_lock_seconds";
/// 0 from the job's start until the first finished lock run (D-6).
pub const LOCK_SUCCESS_GAUGE: &str = "ledger_archive_lock_last_success_timestamp_seconds";

/// `None` when the archive is not enabled.
pub fn job(
    settings: &Settings,
    ledger_control: PgPool,
) -> Result<Option<service::Job>, &'static str> {
    let config = &settings.ledger_archive;
    if !config.enabled {
        return Ok(None);
    }
    let store: Arc<dyn ArchiveStore> =
        Arc::new(S3LedgerArchive::from_config(config, settings.env)?);
    let policy = lock_policy(config);
    let writer = LedgerArchiveWriter::new(ledger_control, store.clone(), policy);
    metrics::gauge!(LOCK_SUCCESS_GAUGE).set(0.0);
    Ok(Some(Box::new(move |shutdown| {
        Box::pin(async move {
            let mut interval = tokio::time::interval(TICK);
            let mut locks_checked: Option<Instant> = None;
            loop {
                tokio::select! {
                    biased;
                    () = shutdown.clone().requested() => return Ok(()),
                    _ = interval.tick() => {
                        archive_due(&writer).await;
                        if locks_checked.is_none_or(|at| at.elapsed() >= LOCK_EVERY)
                            && check_locks(store.as_ref(), policy).await
                        {
                            locks_checked = Some(Instant::now());
                        }
                    },
                }
            }
        })
    })))
}

async fn archive_due(writer: &LedgerArchiveWriter) {
    match writer.run_scheduled().await {
        Ok(None) => {}
        Ok(Some(run)) => {
            for (day, outcome) in run.into_written() {
                tracing::info!(
                    target: "metrilark_worker::ledger_archive",
                    code = "ledger_archive_day_written",
                    %day,
                    ?outcome,
                    "ledger archive day written"
                );
            }
        }
        Err(error) => tracing::warn!(
            target: "metrilark_worker::ledger_archive",
            code = "ledger_archive_failed",
            reason = error.code(),
            "ledger archive run failed"
        ),
    }
}

/// `true` when the run finished; a failed run is retried on the next tick.
async fn check_locks(store: &dyn ArchiveStore, policy: LockPolicy) -> bool {
    let now = Utc::now();
    match extend_locks(store, policy, now).await {
        Ok(report) => {
            publish(report, now);
            true
        }
        Err(error) => {
            tracing::warn!(
                target: "metrilark_worker::ledger_archive",
                code = "ledger_archive_lock_failed",
                reason = error.code(),
                "ledger archive lock run failed"
            );
            false
        }
    }
}

/// An empty archive has no lock to show: the lock gauge stays unset, while
/// the finished run still counts as a success.
fn publish(report: LockReport, finished_at: DateTime<Utc>) {
    if let Some(seconds) = report.min_lock_seconds {
        metrics::gauge!(MIN_LOCK_GAUGE).set(seconds as f64);
    }
    metrics::gauge!(LOCK_SUCCESS_GAUGE).set(finished_at.timestamp() as f64);
    tracing::info!(
        target: "metrilark_worker::ledger_archive",
        code = "ledger_archive_locks_checked",
        objects = report.objects,
        extended = report.extended,
        "ledger archive locks checked"
    );
}

#[cfg(test)]
#[path = "ledger_archive_tests.rs"]
mod tests;
