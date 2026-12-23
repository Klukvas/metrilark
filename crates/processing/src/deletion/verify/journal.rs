//! The journal half of verifying: rows of the entity in journal-pg and both
//! dedup key tables, counted under `journal_maint` like the purge's recount.
use crate::deletion::journal::{PurgeError, PurgeScope, journal_remaining};
use crate::deletion::steps::{StepError, StepFuture};
use sqlx::PgPool;

/// `None` while another session holds the cleanup key.
pub trait JournalRows: Send + Sync {
    fn remaining<'a>(&'a self, scope: &'a PurgeScope) -> StepFuture<'a, Option<i64>>;
}

/// A pool of the `journal_maint` login.
#[derive(Debug, Clone)]
pub struct JournalMaint {
    pool: PgPool,
}

impl JournalMaint {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

const JOURNAL_FAILED: StepError = StepError {
    code: "deletion_verify_journal",
};

impl JournalRows for JournalMaint {
    fn remaining<'a>(&'a self, scope: &'a PurgeScope) -> StepFuture<'a, Option<i64>> {
        Box::pin(async move {
            let mut conn = self.pool.acquire().await.map_err(|_| JOURNAL_FAILED)?;
            match journal_remaining(&mut conn, scope).await {
                Ok(rows) => Ok(rows),
                Err(PurgeError::Aborted { .. }) => {
                    // The session failed its ROLLBACK: it never goes back to the pool.
                    drop(conn.detach());
                    Err(JOURNAL_FAILED)
                }
                Err(PurgeError::Sql { .. }) => Err(JOURNAL_FAILED),
            }
        })
    }
}
