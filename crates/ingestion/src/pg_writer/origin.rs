//! The journal origin a writer admits for. ADR-0001 п. 4 шаг 6: ingestion
//! compares `journal_meta.epoch` with the epoch its configuration expects and
//! does not work without a match. A mismatch is sticky: the journal belongs to
//! another epoch until an operator changes the configuration and restarts.
use crate::journal::{Persistence, UnavailableReason, WriteError};
use crate::journal_pg::{JournalOrigin, PgJournalEngine};
use std::future::Future;
use std::sync::OnceLock;

/// The epoch the configuration names for this journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpectedEpoch {
    Required(i32),
    /// Development only: whatever epoch is active is taken.
    DevelopmentUnchecked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpochError {
    Mismatch {
        expected: i32,
        actual: i32,
    },
    /// No `journal_meta` row in phase `active`.
    NoActiveMeta,
    /// The journal could not be read.
    Unavailable,
}

/// Reads the active `journal_meta` and checks its epoch.
pub async fn verify_epoch(
    engine: &PgJournalEngine,
    expected: ExpectedEpoch,
) -> Result<JournalOrigin, EpochError> {
    checked(engine.active_origin().await, expected)
}

/// What one read of `journal_meta` means for the expected epoch. A journal
/// that could not be read or has no active row is not a mismatch: nothing
/// says it belongs to another epoch.
fn checked<E>(
    read: Result<Option<JournalOrigin>, E>,
    expected: ExpectedEpoch,
) -> Result<JournalOrigin, EpochError> {
    let origin = read
        .map_err(|_| EpochError::Unavailable)?
        .ok_or(EpochError::NoActiveMeta)?;
    matching(origin, expected)
}

fn matching(origin: JournalOrigin, expected: ExpectedEpoch) -> Result<JournalOrigin, EpochError> {
    match expected {
        ExpectedEpoch::Required(epoch) if epoch != origin.epoch => Err(EpochError::Mismatch {
            expected: epoch,
            actual: origin.epoch,
        }),
        _ => Ok(origin),
    }
}

/// The origin of one writer: pinned on construction or on the first write
/// that finds the expected epoch, refused for good on a mismatch.
#[derive(Debug)]
pub(super) struct OriginCell {
    pinned: tokio::sync::Mutex<Option<JournalOrigin>>,
    expected: ExpectedEpoch,
    refusal: OnceLock<EpochError>,
}

impl OriginCell {
    pub(super) fn pinned(origin: JournalOrigin) -> Self {
        Self {
            pinned: tokio::sync::Mutex::new(Some(origin)),
            expected: ExpectedEpoch::DevelopmentUnchecked,
            refusal: OnceLock::new(),
        }
    }

    pub(super) fn pending(expected: ExpectedEpoch) -> Self {
        Self {
            pinned: tokio::sync::Mutex::new(None),
            expected,
            refusal: OnceLock::new(),
        }
    }

    pub(super) fn refusal(&self) -> Option<EpochError> {
        self.refusal.get().copied()
    }

    /// Loads `journal_meta` outside the ingest transaction until it is pinned.
    /// An unreadable journal is retried on the next write; a foreign epoch
    /// is never taken over.
    pub(super) async fn get(&self, engine: &PgJournalEngine) -> Result<JournalOrigin, WriteError> {
        self.settle(|| verify_epoch(engine, self.expected)).await
    }

    /// Keep the epoch seen by the transaction, even if journal_meta has
    /// changed back before the adapter handles its refusal.
    pub(super) fn observe_epoch(&self, actual: i32) -> Result<(), WriteError> {
        if let ExpectedEpoch::Required(expected) = self.expected
            && actual != expected
        {
            let _ = self.refusal.set(EpochError::Mismatch { expected, actual });
        }
        if self.refusal.get().is_some() {
            Err(inconsistent())
        } else {
            Ok(())
        }
    }

    pub(super) async fn settle<F, Fut>(&self, verify: F) -> Result<JournalOrigin, WriteError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<JournalOrigin, EpochError>>,
    {
        if self.refusal.get().is_some() {
            return Err(inconsistent());
        }
        let mut pinned = self.pinned.lock().await;
        // Again under the lock: a write queued behind the one that found the
        // mismatch must not read `journal_meta` anew and pin an epoch that
        // has changed since. The refusal is final.
        if self.refusal.get().is_some() {
            return Err(inconsistent());
        }
        if let Some(origin) = *pinned {
            return Ok(origin);
        }
        match verify().await {
            Ok(origin) => {
                *pinned = Some(origin);
                Ok(origin)
            }
            Err(mismatch @ EpochError::Mismatch { .. }) => {
                let _ = self.refusal.set(mismatch);
                Err(inconsistent())
            }
            Err(EpochError::NoActiveMeta | EpochError::Unavailable) => Err(
                WriteError::unavailable(UnavailableReason::NoPrimary, Persistence::NotWritten),
            ),
        }
    }
}

/// A journal of another epoch is an authority conflict an operator clears.
fn inconsistent() -> WriteError {
    WriteError::unavailable(
        UnavailableReason::AuthorityInconsistent,
        Persistence::NotWritten,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    // The one import of these two that the SQLx source boundary allows
    // (`scripts/ci/cp_source_checks.py`); the test builds no query.
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use uuid::Uuid;

    fn origin(epoch: i32) -> JournalOrigin {
        JournalOrigin {
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
            epoch,
        }
    }

    /// Two writes pass the first refusal check together; the first finds a
    /// foreign epoch. Before the check under the lock the second read
    /// `journal_meta` again, found the epoch changed back and pinned it.
    #[tokio::test]
    async fn a_refusal_found_by_one_write_is_final_for_the_writes_behind_it() {
        let cell = OriginCell::pending(ExpectedEpoch::Required(3));
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let verify = || async {
            let read = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::task::yield_now().await;
            matching(
                origin(if read == 0 { 4 } else { 3 }),
                ExpectedEpoch::Required(3),
            )
        };
        let (first, second) = tokio::join!(cell.settle(verify), cell.settle(verify));
        for result in [first, second] {
            assert!(matches!(
                result,
                Err(WriteError::Unavailable {
                    reason: UnavailableReason::AuthorityInconsistent,
                    ..
                })
            ));
        }
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(cell.refusal().is_some());
    }

    /// Neither is a foreign epoch, whatever epoch is expected: the caller
    /// retries instead of refusing for good.
    #[test]
    fn an_unread_journal_and_one_without_an_active_row_are_not_a_mismatch() {
        for expected in [
            ExpectedEpoch::Required(3),
            ExpectedEpoch::DevelopmentUnchecked,
        ] {
            let unread: Result<Option<JournalOrigin>, &str> = Err("connection refused");
            assert_eq!(checked(unread, expected), Err(EpochError::Unavailable));
            let empty: Result<Option<JournalOrigin>, &str> = Ok(None);
            assert_eq!(checked(empty, expected), Err(EpochError::NoActiveMeta));
        }
        let read: Result<_, &str> = Ok(Some(origin(3)));
        assert_eq!(checked(read, ExpectedEpoch::Required(3)), Ok(origin(3)));
    }

    /// The journal behind a pool that cannot connect is `Unavailable`.
    #[tokio::test]
    async fn a_journal_out_of_reach_is_unavailable() {
        let nowhere = PgConnectOptions::new().host("127.0.0.1").port(1);
        let pool = PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(200))
            .connect_lazy_with(nowhere);
        let engine = PgJournalEngine::new(pool);
        for expected in [
            ExpectedEpoch::Required(3),
            ExpectedEpoch::DevelopmentUnchecked,
        ] {
            let verified = verify_epoch(&engine, expected).await;
            assert_eq!(verified, Err(EpochError::Unavailable));
        }
    }

    /// Both answers are a 503 for this write only: nothing is refused for
    /// good, and the next write that reads the expected epoch pins it.
    #[tokio::test]
    async fn an_unreadable_journal_is_retried_by_the_next_write() {
        for unreadable in [EpochError::NoActiveMeta, EpochError::Unavailable] {
            let cell = OriginCell::pending(ExpectedEpoch::Required(3));
            let refused = cell.settle(|| async { Err(unreadable) }).await;
            assert!(
                matches!(
                    refused,
                    Err(WriteError::Unavailable {
                        reason: UnavailableReason::NoPrimary,
                        persistence: Persistence::NotWritten,
                    })
                ),
                "{unreadable:?}: {refused:?}"
            );
            assert_eq!(cell.refusal(), None, "{unreadable:?}");
            let pinned = cell.settle(|| async { Ok(origin(3)) }).await;
            assert_eq!(pinned.ok(), Some(origin(3)), "{unreadable:?}");
            // Pinned: later writes do not read `journal_meta` again.
            let again = cell.settle(|| async { Err(unreadable) }).await;
            assert_eq!(again.ok(), Some(origin(3)), "{unreadable:?}");
        }
    }

    #[test]
    fn only_the_configured_epoch_is_taken() {
        assert_eq!(
            matching(origin(3), ExpectedEpoch::Required(3)),
            Ok(origin(3))
        );
        assert_eq!(
            matching(origin(4), ExpectedEpoch::Required(3)),
            Err(EpochError::Mismatch {
                expected: 3,
                actual: 4
            })
        );
        assert_eq!(
            matching(origin(4), ExpectedEpoch::DevelopmentUnchecked),
            Ok(origin(4))
        );
    }
}
