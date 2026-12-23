//! Reconciliation with the provider (4-04 S12, ADR-0008 п. 13 step 10,
//! D-16, D-17): every subscription with a provider reference that is not
//! canceled, or changed since `--since`, is read from its provider, then
//! written in one transaction by the webhook's own apply path
//! (`state::from_provider`, `apply::write`, `plan_version`). Nothing is
//! written unless every read answered, so exit code 75 means «nothing
//! changed». `internal` organizations are left alone; `maintenance_pause`
//! rows and the `held` outbox quarantine are not touched (4-07 lifts them).
//!
//! The command of restore step 10 runs while `billing_timers` is paused and
//! therefore ignores the pause; the daily pass in the API honours it and
//! takes a session lock so one instance reconciles at a time.
use super::apply;
use super::checkout_sweep;
use super::mutation::ProviderHandle;
use super::timer::paused;
use crate::auth::{AuthError, transaction::Tx};
use crate::quota_notices::bounded;
use crate::tenancy::TenancyError;
use chrono::{DateTime, Utc};
use metrilark_billing::adapter::ProviderSubscription;
use metrilark_billing::limits::PROVIDER_TIMEOUT;
use metrilark_billing::reconcile::{Ending, FetchFailure, Verdict, fetch_failure, verdict};
use metrilark_billing::state::from_provider;
use metrilark_billing::webhook::ProviderRef;
use metrilark_core::config::PostgresSettings;
use sqlx::Connection;
use std::collections::HashSet;
use uuid::Uuid;

/// The daily pass's session lock, beside the other billing tasks' ones.
pub const TASK_LOCK: i64 = -0x2350_0000_0000_0004;
/// How far back the daily pass looks for subscriptions that ended: a day
/// and an hour, so consecutive passes overlap.
const DAILY_LOOKBACK: chrono::TimeDelta = chrono::TimeDelta::hours(25);

/// What a reconciliation counted. `skipped` rows have no configured
/// provider or are `internal`; `raced` rows changed after the reads began
/// (a webhook was newer) and were left to it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileCounts {
    pub checked: u64,
    pub changed: u64,
    pub unchanged: u64,
    pub missing: u64,
    pub skipped: u64,
    pub raced: u64,
    /// Checkouts closed from the provider's answer: their webhook was lost.
    pub checkouts: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileReport {
    pub ending: Ending,
    pub counts: ReconcileCounts,
}

#[derive(Clone)]
pub struct PgReconcile {
    pool: sqlx::PgPool,
}

impl std::fmt::Debug for PgReconcile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgReconcile").finish_non_exhaustive()
    }
}

/// A subscription to read: its organization, provider and reference.
struct Queued {
    organization: Uuid,
    provider: String,
    reference: ProviderRef,
}

/// A provider's answer, to write.
struct Read {
    organization: Uuid,
    provider: String,
    snapshot: ProviderSubscription,
}

impl PgReconcile {
    pub fn new(settings: &PostgresSettings) -> Result<Self, AuthError> {
        if settings.user != "cp_api" {
            return Err(AuthError::InvalidInput);
        }
        // One session: the daily pass holds its lock on it.
        let mut dedicated = settings.clone();
        dedicated.max_connections = 1;
        Ok(Self {
            pool: crate::postgres::lazy_pool(&dedicated, "control_db")
                .map_err(|_| AuthError::Unavailable)?,
        })
    }

    /// `api billing-reconcile --since`.
    pub async fn reconcile(
        &self,
        providers: &[ProviderHandle<'_>],
        since: DateTime<Utc>,
    ) -> ReconcileReport {
        self.command(providers, since, None).await
    }

    /// The command over the subscriptions of `organizations` only: live
    /// tests share their database with other suites' subscriptions.
    #[cfg(feature = "test-hooks")]
    pub async fn reconcile_for(
        &self,
        providers: &[ProviderHandle<'_>],
        since: DateTime<Utc>,
        organizations: &[Uuid],
    ) -> ReconcileReport {
        let scope: HashSet<Uuid> = organizations.iter().copied().collect();
        self.command(providers, since, Some(&scope)).await
    }

    async fn command(
        &self,
        providers: &[ProviderHandle<'_>],
        since: DateTime<Utc>,
        scope: Option<&HashSet<Uuid>>,
    ) -> ReconcileReport {
        let mut counts = ReconcileCounts::default();
        let ending = match self.pool.acquire().await {
            Ok(connection) => {
                let mut connection = connection.detach();
                pass(&mut connection, providers, since, scope, &mut counts).await
            }
            Err(error) => {
                // Logs the cause; the ending says the rest.
                let _logged = TenancyError::db(error);
                Ending::Failed
            }
        };
        ReconcileReport { ending, counts }
    }

    /// The daily pass (D-17); `None` when another instance holds the lock
    /// or a `billing_timers`/`all` pause stops it.
    pub async fn daily(
        &self,
        providers: &[ProviderHandle<'_>],
    ) -> Result<Option<ReconcileReport>, TenancyError> {
        self.daily_in(providers, None).await
    }

    /// The daily pass over `organizations` only.
    #[cfg(feature = "test-hooks")]
    pub async fn daily_for(
        &self,
        providers: &[ProviderHandle<'_>],
        organizations: &[Uuid],
    ) -> Result<Option<ReconcileReport>, TenancyError> {
        let scope: HashSet<Uuid> = organizations.iter().copied().collect();
        self.daily_in(providers, Some(&scope)).await
    }

    async fn daily_in(
        &self,
        providers: &[ProviderHandle<'_>],
        scope: Option<&HashSet<Uuid>>,
    ) -> Result<Option<ReconcileReport>, TenancyError> {
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(TenancyError::db)?
            .detach();
        let acquired = sqlx::query!(
            "/*cp:billing_reconcile_task_lock*/ SELECT pg_try_advisory_lock($1) AS acquired",
            TASK_LOCK
        )
        .fetch_one(&mut connection)
        .await
        .map_err(TenancyError::db)?
        .acquired
        .unwrap_or(false);
        if !acquired {
            return Ok(None);
        }
        let mut read = connection.begin().await.map_err(TenancyError::db)?;
        bounded(&mut read).await?;
        let stopped = paused(&mut read).await?;
        let now = crate::auth::transaction::now(&mut read).await?;
        read.commit().await.map_err(TenancyError::db)?;
        if stopped {
            return Ok(None);
        }
        let mut counts = ReconcileCounts::default();
        let since = now - DAILY_LOOKBACK;
        let ending = pass(&mut connection, providers, since, scope, &mut counts).await;
        Ok(Some(ReconcileReport { ending, counts }))
    }
}

/// Reads, then writes; the ending of the whole reconciliation.
async fn pass<C: Connection<Database = sqlx::Postgres>>(
    connection: &mut C,
    providers: &[ProviderHandle<'_>],
    since: DateTime<Utc>,
    scope: Option<&HashSet<Uuid>>,
    counts: &mut ReconcileCounts,
) -> Ending {
    let (queued, read_at) = match queue(connection, since, scope, counts).await {
        Ok(queued) => queued,
        Err(_) => return Ending::Failed,
    };
    let reads = match fetch(providers, queued, counts).await {
        Some(reads) => reads,
        None => return Ending::ProviderUnavailable,
    };
    if write(connection, reads, read_at, counts).await.is_err() {
        // Nothing of the transaction stays: the counts of a failed
        // write describe the reads only.
        counts.changed = 0;
        counts.unchanged = 0;
        counts.raced = 0;
        return Ending::Failed;
    }
    match checkout_sweep::sweep(connection, providers, since, scope, counts).await {
        Ok(()) => Ending::Reconciled,
        Err(_) => Ending::Failed,
    }
}

/// The subscriptions to read, and the database time the reads start at.
async fn queue<C: Connection<Database = sqlx::Postgres>>(
    connection: &mut C,
    since: DateTime<Utc>,
    scope: Option<&HashSet<Uuid>>,
    counts: &mut ReconcileCounts,
) -> Result<(Vec<Queued>, DateTime<Utc>), TenancyError> {
    let mut tx = connection.begin().await.map_err(TenancyError::db)?;
    bounded(&mut tx).await?;
    let read_at = crate::auth::transaction::now(&mut tx).await?;
    let internal: HashSet<Uuid>=sqlx::query!("/*cp:billing_reconcile_internal*/ SELECT organization_id FROM public.organization_billing_state WHERE billing_state='internal'").fetch_all(&mut *tx).await.map_err(TenancyError::db)?.into_iter().filter_map(|row| row.organization_id).collect();
    let rows=sqlx::query!("/*cp:billing_reconcile_subscriptions*/ SELECT organization_id,provider,provider_ref FROM public.subscription WHERE provider_ref IS NOT NULL AND (state<>'canceled' OR updated_at>=$1) ORDER BY organization_id",since).fetch_all(&mut *tx).await.map_err(TenancyError::db)?;
    tx.commit().await.map_err(TenancyError::db)?;
    let mut queued = Vec::new();
    for row in rows {
        if scope.is_some_and(|scope| !scope.contains(&row.organization_id)) {
            continue;
        }
        let reference = row
            .provider_ref
            .and_then(|raw| ProviderRef::try_from(raw).ok());
        match (row.provider, reference) {
            (Some(provider), Some(reference)) if !internal.contains(&row.organization_id) => {
                queued.push(Queued {
                    organization: row.organization_id,
                    provider,
                    reference,
                });
            }
            _ => counts.skipped += 1,
        }
    }
    Ok((queued, read_at))
}

/// Every provider read; `None` as soon as one goes unanswered (D-16).
async fn fetch(
    providers: &[ProviderHandle<'_>],
    queued: Vec<Queued>,
    counts: &mut ReconcileCounts,
) -> Option<Vec<Read>> {
    let mut reads = Vec::new();
    for item in queued {
        let Some(provider) = providers.iter().find(|p| p.name == item.provider) else {
            counts.skipped += 1;
            continue;
        };
        counts.checked += 1;
        let answer = tokio::time::timeout(
            PROVIDER_TIMEOUT,
            provider.adapter.fetch_subscription(&item.reference),
        )
        .await;
        let failure = match answer {
            Ok(Ok(snapshot)) if snapshot.subscription_ref == item.reference => {
                reads.push(Read {
                    organization: item.organization,
                    provider: item.provider,
                    snapshot,
                });
                continue;
            }
            Ok(Ok(_)) => FetchFailure::Unavailable,
            Ok(Err(error)) => fetch_failure(Some(error)),
            Err(_) => fetch_failure(None),
        };
        match failure {
            FetchFailure::Missing => counts.missing += 1,
            FetchFailure::Unavailable => {
                tracing::warn!(target: "metrilark_storage::billing", code = "billing_reconcile_provider_unavailable", "provider did not answer; reconciliation wrote nothing");
                return None;
            }
        }
    }
    Some(reads)
}

/// One transaction for every answer, organization by organization in id
/// order, each locked as the webhook locks it.
async fn write<C: Connection<Database = sqlx::Postgres>>(
    connection: &mut C,
    reads: Vec<Read>,
    read_at: DateTime<Utc>,
    counts: &mut ReconcileCounts,
) -> Result<(), TenancyError> {
    let mut tx = connection.begin().await.map_err(TenancyError::db)?;
    bounded(&mut tx).await?;
    let now = apply::database_now(&mut tx).await?;
    for read in reads {
        settle(&mut tx, &read, read_at, now, counts).await?;
    }
    tx.commit().await.map_err(TenancyError::db)
}

async fn settle(
    tx: &mut Tx<'_>,
    read: &Read,
    read_at: DateTime<Utc>,
    now: DateTime<Utc>,
    counts: &mut ReconcileCounts,
) -> Result<(), TenancyError> {
    let stored = apply::lock(tx, read.organization)
        .await?
        .map(|locked| locked.subscription)
        .filter(|stored| stored.updated_at <= read_at);
    let Some(stored) = stored else {
        counts.raced += 1;
        return Ok(());
    };
    let row = from_provider(Some(&stored.row), &read.snapshot, now);
    match verdict(&stored.row, &row) {
        Verdict::Unchanged => counts.unchanged += 1,
        Verdict::Changed { resumed } => {
            apply::write(tx, &read.provider, read.organization, Some(&stored), &row).await?;
            if resumed {
                apply::resumed(tx, read.organization).await?;
            }
            counts.changed += 1;
        }
    }
    Ok(())
}
