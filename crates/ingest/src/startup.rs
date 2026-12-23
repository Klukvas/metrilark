//! Bounded prebind checks and shared readiness state for runtime monitors.
use metrilark_core::config::Settings;
use metrilark_core::health::{Probe, ProbeError, ProbeFuture};
use metrilark_core::shutdown::Shutdown;
use metrilark_ingestion::pg_control::{PgControl, SaltStorageError};
use metrilark_ingestion::pg_writer::{EpochError, ExpectedEpoch, PgJournalWriter, verify_epoch};
use metrilark_server::service::{Job, StartupCheck};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;
use tokio::time::Instant;

const CHECK_TIMEOUT: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const EPOCH_INTERVAL: Duration = Duration::from_secs(5);
type CheckFuture<'a, E> = Pin<Box<dyn Future<Output = Result<(), E>> + Send + 'a>>;

pub fn expected_epoch(settings: &Settings) -> Result<ExpectedEpoch, &'static str> {
    match settings.ingest.journal_epoch {
        Some(epoch) => Ok(ExpectedEpoch::Required(epoch)),
        None if metrilark_core::deploy::is_deployed(settings.env) => Err("ingest_journal_epoch"),
        None => Ok(ExpectedEpoch::DevelopmentUnchecked),
    }
}

pub fn check(epoch: EpochGuard, salt: SaltGuard) -> StartupCheck {
    Box::pin(async move { bounded_checks(epoch.verify(), salt.source.verify()).await })
}

async fn bounded_checks(
    epoch: impl Future<Output = Result<(), EpochError>>,
    salt: impl Future<Output = Result<(), SaltStorageError>>,
) -> Result<(), &'static str> {
    let (epoch, salt) = tokio::join!(
        tokio::time::timeout(CHECK_TIMEOUT, epoch),
        tokio::time::timeout(CHECK_TIMEOUT, salt),
    );
    match epoch {
        Ok(Err(EpochError::Mismatch { .. })) => return Err("journal_epoch_mismatch"),
        Ok(Err(EpochError::NoActiveMeta)) => return Err("journal_no_active_meta"),
        _ => {}
    }
    match salt {
        Ok(Err(SaltStorageError::NotUnlogged)) => Err("ingest_salt_not_unlogged"),
        Ok(Err(SaltStorageError::Missing)) => Err("ingest_salt_missing"),
        _ => Ok(()),
    }
}

// The small I/O seams let the actual probes and jobs share deterministic fake
// verification results in tests, including a read that never completes.
trait EpochSource: Send + Sync {
    fn refusal(&self) -> bool;
    fn verify(&self) -> CheckFuture<'_, EpochError>;
}

struct WriterEpoch {
    writer: Arc<PgJournalWriter>,
    expected: ExpectedEpoch,
}

impl EpochSource for WriterEpoch {
    fn refusal(&self) -> bool {
        self.writer.epoch_refusal().is_some()
    }

    fn verify(&self) -> CheckFuture<'_, EpochError> {
        Box::pin(async {
            verify_epoch(self.writer.engine(), self.expected)
                .await
                .map(|_| ())
        })
    }
}

const UNCONFIRMED: u8 = 0;
const VERIFIED: u8 = 1;
const NO_ACTIVE_META: u8 = 2;
const REFUSED: u8 = 3;

/// One epoch status shared by prebind verification, readiness and the monitor.
#[derive(Clone)]
pub struct EpochGuard {
    source: Arc<dyn EpochSource>,
    status: Arc<AtomicU8>,
    expected: ExpectedEpoch,
}

impl std::fmt::Debug for EpochGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EpochGuard")
            .field("expected", &self.expected)
            .finish_non_exhaustive()
    }
}

impl EpochGuard {
    pub fn new(writer: Arc<PgJournalWriter>, expected: ExpectedEpoch) -> Self {
        Self {
            source: Arc::new(WriterEpoch { writer, expected }),
            status: Arc::new(AtomicU8::new(UNCONFIRMED)),
            expected,
        }
    }

    async fn verify(&self) -> Result<(), EpochError> {
        let result = self.source.verify().await;
        let next = match result {
            Ok(()) => VERIFIED,
            Err(EpochError::NoActiveMeta) => NO_ACTIVE_META,
            Err(EpochError::Mismatch { .. }) => REFUSED,
            Err(EpochError::Unavailable) => return result,
        };
        // A fatal observation cannot be cleared by any later successful read.
        let _ = self
            .status
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
                (current != REFUSED).then_some(next)
            });
        result
    }

    fn refused(&self) -> bool {
        self.status.load(Ordering::SeqCst) == REFUSED || self.source.refusal()
    }

    fn needs_verification(&self) -> bool {
        matches!(self.expected, ExpectedEpoch::Required(_))
            || self.status.load(Ordering::SeqCst) != VERIFIED
    }

    pub fn job(self) -> Job {
        Box::new(move |shutdown| Box::pin(watch_epoch(self, shutdown)))
    }
}

impl Probe for EpochGuard {
    fn name(&self) -> &'static str {
        "journal_epoch"
    }

    fn check(&self) -> ProbeFuture<'_> {
        Box::pin(async move {
            if self.refused() {
                Err(ProbeError::new("journal_epoch_mismatch"))
            } else {
                match self.status.load(Ordering::SeqCst) {
                    VERIFIED => Ok(()),
                    NO_ACTIVE_META => Err(ProbeError::new("journal_no_active_meta")),
                    _ => Err(ProbeError::new("journal_epoch_unconfirmed")),
                }
            }
        })
    }
}

trait SaltSource: Send + Sync {
    fn confirmed(&self) -> bool;
    fn refusal(&self) -> Option<SaltStorageError>;
    fn verify(&self) -> CheckFuture<'_, SaltStorageError>;
}

impl SaltSource for PgControl {
    fn confirmed(&self) -> bool {
        self.salt_storage_confirmed()
    }
    fn refusal(&self) -> Option<SaltStorageError> {
        self.salt_storage_refusal()
    }
    fn verify(&self) -> CheckFuture<'_, SaltStorageError> {
        Box::pin(async move { self.ensure_salt_storage().await })
    }
}

/// Uses the same sticky salt state as lookups and background refreshes.
#[derive(Clone)]
pub struct SaltGuard {
    source: Arc<dyn SaltSource>,
}

impl std::fmt::Debug for SaltGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaltGuard").finish_non_exhaustive()
    }
}

impl SaltGuard {
    pub fn new(control: Arc<PgControl>) -> Self {
        Self { source: control }
    }

    pub fn job(self) -> Job {
        Box::new(move |shutdown| Box::pin(watch_salt(self, shutdown)))
    }
}

impl Probe for SaltGuard {
    fn name(&self) -> &'static str {
        "salt_storage"
    }

    fn check(&self) -> ProbeFuture<'_> {
        Box::pin(async move {
            match self.source.refusal() {
                Some(SaltStorageError::NotUnlogged) => {
                    Err(ProbeError::new("ingest_salt_not_unlogged"))
                }
                Some(SaltStorageError::Missing) => Err(ProbeError::new("ingest_salt_missing")),
                _ if self.source.confirmed() => Ok(()),
                _ => Err(ProbeError::new("ingest_salt_unconfirmed")),
            }
        })
    }
}

async fn watch_epoch(epoch: EpochGuard, shutdown: Shutdown) -> Result<(), ()> {
    let mut ticks = tokio::time::interval(POLL_INTERVAL);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let stopped = shutdown.requested();
    tokio::pin!(stopped);
    let mut pending: Option<CheckFuture<'_, EpochError>> = None;
    let mut next_check = Instant::now()
        + if epoch.status.load(Ordering::SeqCst) == UNCONFIRMED {
            Duration::ZERO
        } else {
            EPOCH_INTERVAL
        };
    loop {
        tokio::select! {
            biased;
            () = &mut stopped => return Ok(()),
            _ = ticks.tick() => {
                if epoch.refused() {
                    tracing::error!(code = "journal_epoch_mismatch", "journal epoch refused, stopping ingestion");
                    return Err(());
                }
                if pending.is_none() && epoch.needs_verification() && Instant::now() >= next_check {
                    pending = Some(Box::pin(async {
                        tokio::time::timeout(CHECK_TIMEOUT, epoch.verify()).await
                            .unwrap_or(Err(EpochError::Unavailable))
                    }));
                    next_check = Instant::now() + EPOCH_INTERVAL;
                }
            }
            result = complete(&mut pending) => {
                pending = None;
                if matches!(result, Err(EpochError::Mismatch { .. })) {
                    tracing::error!(code = "journal_epoch_mismatch", "journal epoch refused, stopping ingestion");
                    return Err(());
                }
            }
        }
    }
}

async fn watch_salt(salt: SaltGuard, shutdown: Shutdown) -> Result<(), ()> {
    let mut ticks = tokio::time::interval(POLL_INTERVAL);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let stopped = shutdown.requested();
    tokio::pin!(stopped);
    let mut pending: Option<CheckFuture<'_, SaltStorageError>> = None;
    loop {
        tokio::select! {
            biased;
            () = &mut stopped => return Ok(()),
            _ = ticks.tick() => {
                if let Some(error @ (SaltStorageError::NotUnlogged | SaltStorageError::Missing)) = salt.source.refusal() {
                    return salt_fatal(error);
                }
                if pending.is_none() && !salt.source.confirmed() {
                    pending = Some(Box::pin(async {
                        tokio::time::timeout(CHECK_TIMEOUT, salt.source.verify()).await
                            .unwrap_or(Err(SaltStorageError::Unavailable))
                    }));
                }
            }
            result = complete(&mut pending) => {
                pending = None;
                if let Err(error @ (SaltStorageError::NotUnlogged | SaltStorageError::Missing)) = result {
                    return salt_fatal(error);
                }
            }
        }
    }
}

async fn complete<E>(pending: &mut Option<CheckFuture<'_, E>>) -> Result<(), E> {
    match pending {
        Some(check) => check.await,
        None => std::future::pending().await,
    }
}

fn salt_fatal(error: SaltStorageError) -> Result<(), ()> {
    match error {
        SaltStorageError::NotUnlogged => tracing::error!(
            code = "ingest_salt_not_unlogged",
            "salt storage refused, stopping ingestion"
        ),
        SaltStorageError::Missing => tracing::error!(
            code = "ingest_salt_missing",
            "salt storage refused, stopping ingestion"
        ),
        SaltStorageError::Unavailable => return Ok(()),
    }
    Err(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_core::config::EnvSource;
    use std::collections::HashMap;

    #[test]
    fn only_deployed_environments_require_an_explicit_epoch() {
        for (environment, required) in [
            (None, false),
            (Some("development"), false),
            (Some("test"), false),
            (Some("staging"), true),
            (Some("production"), true),
        ] {
            let overrides = environment
                .map(|env| HashMap::from([("METRILARK__ENV".to_owned(), env.to_owned())]))
                .unwrap_or_default();
            let settings = Settings::load_from(EnvSource::Map(overrides)).unwrap();
            assert_eq!(
                expected_epoch(&settings),
                if required {
                    Err("ingest_journal_epoch")
                } else {
                    Ok(ExpectedEpoch::DevelopmentUnchecked)
                }
            );
            let settings = Settings {
                ingest: metrilark_core::config::IngestSettings {
                    journal_epoch: Some(7),
                    ..settings.ingest
                },
                ..settings
            };
            assert_eq!(expected_epoch(&settings), Ok(ExpectedEpoch::Required(7)));
        }
    }
}

#[cfg(test)]
mod monitor_tests;
