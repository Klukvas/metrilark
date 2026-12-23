//! Per-adapter salt safety gate, shared by startup and every record load.
use super::{SaltStorageError, source::LoadError};
use crate::{
    decision::salt_dates,
    journal::{Coverage, TimezoneState, VisitorSalt},
};
use chrono::{DateTime, NaiveDate, Utc};
use secrecy::SecretSlice;
use std::{
    future::Future,
    sync::atomic::{AtomicU8, Ordering},
};
use tokio::sync::Mutex;

#[derive(Default)]
pub(super) struct SaltStorage {
    // 0 unchecked, 1 confirmed, 2 LOGGED/temporary, 3 missing. Only a new
    // adapter can reset a refusal; a startup success cannot overwrite it.
    state: AtomicU8,
    check: Mutex<()>,
}

impl SaltStorage {
    fn result(&self) -> Option<Result<(), SaltStorageError>> {
        match self.state.load(Ordering::Acquire) {
            1 => Some(Ok(())),
            2 => Some(Err(SaltStorageError::NotUnlogged)),
            3 => Some(Err(SaltStorageError::Missing)),
            _ => None,
        }
    }

    pub(super) fn confirmed(&self) -> bool {
        self.result() == Some(Ok(()))
    }

    pub(super) fn refusal(&self) -> Option<SaltStorageError> {
        self.result().and_then(Result::err)
    }

    fn confirm(&self) {
        let _ = self
            .state
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);
    }

    pub(super) async fn ensure<F, R>(&self, verify: F) -> Result<(), SaltStorageError>
    where
        F: FnOnce() -> R,
        R: Future<Output = Result<(), SaltStorageError>>,
    {
        if let Some(result) = self.result() {
            return result;
        }
        // Cancellation drops this guard without leaving an in-flight marker.
        let _check = self.check.lock().await;
        if let Some(result) = self.result() {
            return result;
        }
        match verify().await {
            Ok(()) => self.confirm(),
            Err(SaltStorageError::NotUnlogged) => self.state.store(2, Ordering::Release),
            Err(SaltStorageError::Missing) => self.state.store(3, Ordering::Release),
            Err(SaltStorageError::Unavailable) => return Err(SaltStorageError::Unavailable),
        }
        self.result().expect("verification completed")
    }
}

pub(super) trait SaltSource: Sync {
    fn verify(&self) -> impl Future<Output = Result<(), SaltStorageError>> + Send;
    fn fetch(
        &self,
        timezone: &str,
        date: NaiveDate,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, LoadError>> + Send;
    fn insert(
        &self,
        timezone: &str,
        date: NaiveDate,
    ) -> impl Future<Output = Result<(), LoadError>> + Send;
}

/// Read one salt for every date the writer may stamp during this snapshot.
/// Verify before even fetching: existing rows must not bypass a refusal.
pub(super) async fn load_salts(
    storage: &SaltStorage,
    source: &impl SaltSource,
    timezone: &TimezoneState,
    now: DateTime<Utc>,
) -> Result<Vec<VisitorSalt>, LoadError> {
    storage
        .ensure(|| source.verify())
        .await
        .map_err(|_| LoadError::Unavailable)?;
    let mut salts = Vec::new();
    for needed in salt_dates(timezone, now) {
        let name = needed.zone.name();
        let bytes = match source.fetch(name, needed.date).await? {
            Some(bytes) => bytes,
            None => {
                source.insert(name, needed.date).await?;
                source
                    .fetch(name, needed.date)
                    .await?
                    .ok_or(LoadError::Unavailable)?
            }
        };
        salts.push(VisitorSalt {
            timezone: needed.zone,
            analytic_date: needed.date,
            usage: Coverage {
                from: needed.from,
                until: needed.until,
            },
            bytes: SecretSlice::from(bytes),
        });
    }
    Ok(salts)
}

#[cfg(test)]
mod tests;
