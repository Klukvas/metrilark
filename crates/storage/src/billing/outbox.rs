//! The provider outbox sender (4-04 S11, ADR-0007 п. 6): provider calls that
//! a transaction decided — `cancel_at_period_end` of a deletion request
//! (`lifecycle_schedule`), `resume` of its cancel, `cancel_now` of the 4-06
//! fence — go out only after that transaction committed, from here.
//!
//! One task in every API process, under a session advisory lock so one
//! instance sends at a time, idle while a `maintenance_pause` row
//! `billing_timers` or `all` exists. A pass reads the waiting rows oldest
//! first, then sends each due one in its own transaction under the row's
//! lock and writes the result there: `done`, a retry with backoff, or
//! `failed` for a provider's refusal. `held` rows (the restore quarantine of
//! 4-07) are never touched and hold the later rows of their organization.
//!
//! Delivery is at least once: if the result's COMMIT is lost after the
//! provider accepted, the next pass repeats the call. Cancelling, cancelling
//! at the period end and resuming are idempotent at the provider.
use super::mutation::ProviderHandle;
use super::timer::paused;
use crate::auth::{AuthError, transaction::Tx};
use crate::quota_notices::bounded;
use crate::tenancy::TenancyError;
use metrilark_billing::adapter::AdapterError;
use metrilark_billing::limits::PROVIDER_TIMEOUT;
use metrilark_billing::outbox::{
    CallFailure, OUTBOX_BATCH, OutboxKind, Outcome, QueueState, QueuedRow, outcome, retry_delay,
    sendable,
};
use metrilark_billing::webhook::ProviderRef;
use metrilark_core::config::PostgresSettings;
use sqlx::Connection;
use std::collections::{HashSet, VecDeque};
use uuid::Uuid;

/// The sender's session lock, beside the quota letters' and the timer's.
pub const TASK_LOCK: i64 = -0x2350_0000_0000_0003;

/// What one pass did, for the job's log line and tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct OutboxRun {
    /// Another instance held the task lock: this one did nothing.
    pub skipped: bool,
    /// A `maintenance_pause` row stopped the pass before any call.
    pub paused: bool,
    pub sent: u64,
    /// Calls that failed and wait for their retry.
    pub retried: u64,
    /// Calls the provider refused: `failed`, not repeated.
    pub refused: u64,
    /// Rows whose transaction failed and rolled back this pass.
    pub errors: u64,
}

#[derive(Clone)]
pub struct PgProviderOutbox {
    pool: sqlx::PgPool,
}

impl std::fmt::Debug for PgProviderOutbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgProviderOutbox").finish_non_exhaustive()
    }
}

/// A row under its lock, as the call needs it.
struct Call {
    kind: OutboxKind,
    provider: String,
    provider_ref: String,
    attempts: i32,
}

impl PgProviderOutbox {
    pub fn new(settings: &PostgresSettings) -> Result<Self, AuthError> {
        if settings.user != "cp_api" {
            return Err(AuthError::InvalidInput);
        }
        // One session: it holds the lock and runs every transaction of a pass.
        let mut dedicated = settings.clone();
        dedicated.max_connections = 1;
        Ok(Self {
            pool: crate::postgres::lazy_pool(&dedicated, "control_db")
                .map_err(|_| AuthError::Unavailable)?,
        })
    }

    /// One pass over the whole queue with the configured `providers`.
    pub async fn run(&self, providers: &[ProviderHandle<'_>]) -> Result<OutboxRun, TenancyError> {
        self.pass(providers, None).await
    }

    /// One pass that sends only the rows of `organizations`: live tests
    /// share their database with other suites' rows.
    #[cfg(feature = "test-hooks")]
    pub async fn run_for(
        &self,
        providers: &[ProviderHandle<'_>],
        organizations: &[Uuid],
    ) -> Result<OutboxRun, TenancyError> {
        let scope: HashSet<Uuid> = organizations.iter().copied().collect();
        self.pass(providers, Some(&scope)).await
    }

    async fn pass(
        &self,
        providers: &[ProviderHandle<'_>],
        scope: Option<&HashSet<Uuid>>,
    ) -> Result<OutboxRun, TenancyError> {
        // Detached: the connection closes on every return, error or task
        // cancellation, and the session lock goes with it, never back to a pool.
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(TenancyError::db)?
            .detach();
        let acquired = sqlx::query!(
            "/*cp:billing_outbox_task_lock*/ SELECT pg_try_advisory_lock($1) AS acquired",
            TASK_LOCK
        )
        .fetch_one(&mut connection)
        .await
        .map_err(TenancyError::db)?
        .acquired
        .unwrap_or(false);
        if !acquired {
            return Ok(OutboxRun {
                skipped: true,
                ..OutboxRun::default()
            });
        }
        let mut read = connection.begin().await.map_err(TenancyError::db)?;
        bounded(&mut read).await?;
        if paused(&mut read).await? {
            read.commit().await.map_err(TenancyError::db)?;
            return Ok(OutboxRun {
                paused: true,
                ..OutboxRun::default()
            });
        }
        let mut due = queue(&mut read, scope).await?;
        read.commit().await.map_err(TenancyError::db)?;
        let mut run = OutboxRun::default();
        // An organization whose call did not go through keeps its later
        // calls for the next pass: they must not overtake it.
        let mut stopped = HashSet::new();
        while let Some(row) = due.pop_front() {
            if stopped.contains(&row.organization) {
                continue;
            }
            let mut tx = connection.begin().await.map_err(TenancyError::db)?;
            bounded(&mut tx).await?;
            let result = send(&mut tx, providers, row.id).await;
            let sent = match result {
                Ok(sent) => tx.commit().await.map(|()| sent).map_err(TenancyError::db),
                // Dropping the transaction rolls it back.
                Err(error) => Err(error),
            };
            match sent {
                Ok(Some(Outcome::Done)) => run.sent += 1,
                Ok(Some(Outcome::Retry { .. })) => {
                    run.retried += 1;
                    stopped.insert(row.organization);
                }
                Ok(Some(Outcome::Failed { .. })) => run.refused += 1,
                // Taken by someone else meanwhile (held by a restore): skip it.
                Ok(None) => {
                    stopped.insert(row.organization);
                }
                Err(_) => {
                    run.errors += 1;
                    stopped.insert(row.organization);
                }
            }
        }
        Ok(run)
    }
}

/// The rows to send this pass, at most [`OUTBOX_BATCH`], oldest first.
async fn queue(
    tx: &mut Tx<'_>,
    scope: Option<&HashSet<Uuid>>,
) -> Result<VecDeque<QueuedRow>, TenancyError> {
    let now = crate::auth::transaction::now(tx).await?;
    let rows=sqlx::query!("/*cp:billing_outbox_queue*/ SELECT id,organization_id,state,next_attempt_at FROM public.provider_outbox WHERE state IN ('pending','held') ORDER BY created_at,id").fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    let waiting: Vec<QueuedRow> = rows
        .into_iter()
        .filter(|row| scope.is_none_or(|scope| scope.contains(&row.organization_id)))
        .map(|row| QueuedRow {
            id: row.id,
            organization: row.organization_id,
            state: if row.state == "held" {
                QueueState::Held
            } else {
                QueueState::Pending
            },
            next_attempt_at: row.next_attempt_at,
        })
        .collect();
    let batch = usize::try_from(OUTBOX_BATCH).unwrap_or(usize::MAX);
    Ok(sendable(&waiting, now).into_iter().take(batch).collect())
}

/// Sends one row under its lock and writes the result; `None` if the row is
/// no longer `pending`.
async fn send(
    tx: &mut Tx<'_>,
    providers: &[ProviderHandle<'_>],
    id: Uuid,
) -> Result<Option<Outcome>, TenancyError> {
    let Some(call) = locked(tx, id).await? else {
        return Ok(None);
    };
    let result = deliver(providers, &call).await;
    let outcome = outcome(result);
    match outcome {
        Outcome::Done => {
            sqlx::query!("/*cp:billing_outbox_done*/ UPDATE public.provider_outbox SET state='done',done_at=now(),attempts=attempts+1,last_error_code=NULL WHERE id=$1",id).execute(&mut **tx).await.map_err(TenancyError::db)?;
        }
        Outcome::Retry { code } => {
            let attempts = call.attempts.saturating_add(1);
            let next = crate::auth::transaction::now(tx).await? + retry_delay(attempts);
            sqlx::query!("/*cp:billing_outbox_retry*/ UPDATE public.provider_outbox SET attempts=$2,next_attempt_at=$3,last_error_code=$4 WHERE id=$1",id,attempts,next,code).execute(&mut **tx).await.map_err(TenancyError::db)?;
            tracing::warn!(target: "metrilark_storage::billing", code = "provider_outbox_retry", reason = code, kind = call.kind.as_str(), attempts, "provider call failed; retrying later");
        }
        Outcome::Failed { code } => {
            sqlx::query!("/*cp:billing_outbox_failed*/ UPDATE public.provider_outbox SET state='failed',done_at=now(),attempts=attempts+1,last_error_code=$2 WHERE id=$1",id,code).execute(&mut **tx).await.map_err(TenancyError::db)?;
            tracing::warn!(target: "metrilark_storage::billing", code = "provider_outbox_refused", reason = code, kind = call.kind.as_str(), "provider refused a queued call");
        }
    }
    Ok(Some(outcome))
}

/// The row under `FOR UPDATE`, if it is still `pending`.
async fn locked(tx: &mut Tx<'_>, id: Uuid) -> Result<Option<Call>, TenancyError> {
    let row=sqlx::query!("/*cp:billing_outbox_lock*/ SELECT kind,provider,provider_ref,state,attempts FROM public.provider_outbox WHERE id=$1 FOR UPDATE",id).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    let Some(row) = row.filter(|row| row.state == "pending") else {
        return Ok(None);
    };
    Ok(Some(Call {
        kind: OutboxKind::parse(&row.kind).ok_or_else(crate::tenancy::orgs::stored)?,
        provider: row.provider,
        provider_ref: row.provider_ref,
        attempts: row.attempts,
    }))
}

/// One provider call within `PROVIDER_TIMEOUT`.
async fn deliver(providers: &[ProviderHandle<'_>], call: &Call) -> Result<(), CallFailure> {
    let provider = providers
        .iter()
        .find(|provider| provider.name == call.provider)
        .ok_or(CallFailure::NotConfigured)?;
    let reference =
        ProviderRef::try_from(call.provider_ref.clone()).map_err(|_| CallFailure::BadReference)?;
    let adapter = provider.adapter;
    let request = async {
        match call.kind {
            OutboxKind::CancelNow => adapter.cancel_now(&reference).await,
            OutboxKind::CancelAtPeriodEnd => adapter.cancel_at_period_end(&reference).await,
            OutboxKind::Resume => adapter.resume(&reference).await,
        }
    };
    match tokio::time::timeout(PROVIDER_TIMEOUT, request).await {
        Ok(result) => result.map_err(|error: AdapterError| CallFailure::Adapter(error)),
        Err(_) => Err(CallFailure::Timeout),
    }
}
