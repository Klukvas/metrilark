//! Steps under `cp_failover` (data-model, ADR-0008 п. 14): the maintenance
//! pause of step 1 and its removal at step 16, and step 5's `auth revoke-all`
//! and `auth expire-tokens`. Every call is one transaction with its
//! `operator_event` row, and a repeat leaves the same state. The ledger
//! epoch CAS (`ledger_epoch`) is crate-private: only the restore entrypoint
//! calls it. `registry reconcile` lives in [`reconcile`] (S11); the seed
//! producer's events go to `operator_event` through [`SeedEventLog`] (S15).
//! The restore steps 1, 3a, 5, 5a, 6, 10, 11a and 16 are [`steps`] and
//! [`quarantine`] (S22); the reads of step 15, `restore verify`, are
//! [`verify`] (S23a). Steps 12–14 record their result here (S23b).
//! [`Failover::for_failover`] runs the same steps for
//! `metrilark failover` (4-08 S18): their rows are `failover.run` ([`audit`]).

pub mod audit;
mod auth;
pub(crate) mod ledger_epoch;
pub mod ledger_gap;
mod maintenance;
pub mod quarantine;
pub mod reconcile;
mod replay;
mod replay_guard;
mod seed_events;
pub mod steps;
mod transition;
pub mod verify;

pub use audit::{FailoverProgress, Run};
pub use auth::TokensExpired;
pub use maintenance::MaintenanceJob;
pub use quarantine::{BillingRelease, Quarantined};
pub use seed_events::SeedEventLog;
pub use steps::{Reapplied, Released, RestoreMode};
pub use verify::SaltStep;

use metrilark_processing::sqlx_error_class;
use sqlx::PgPool;
use thiserror::Error;

/// The steps over one `cp_failover` pool; the caller owns the login.
#[derive(Debug, Clone)]
pub struct Failover {
    pool: PgPool,
    run: Run,
}

impl Failover {
    /// The steps of `metrilark restore`: rows are `restore.run`.
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            run: Run::Restore,
        }
    }

    /// The steps of one `metrilark failover` operation: rows are
    /// `failover.run` with the operation's id.
    pub fn for_failover(pool: PgPool, operation: uuid::Uuid) -> Self {
        Self {
            pool,
            run: Run::Failover(operation),
        }
    }

    /// A row of a step that has no SQL of its own (fencing, promotion, the
    /// journal hand-off, opening ingestion), under this run's action.
    pub async fn record_step(
        &self,
        step: &str,
        details: serde_json::Value,
    ) -> Result<(), FailoverError> {
        if matches!(self.run, Run::Restore) && !matches!(step, "12" | "13" | "14") {
            return Err(FailoverError("restore_step_unknown"));
        }
        // Preflight diagnostics may be recorded without a mutation. Only
        // the transaction holding the pause may confirm a successful change.
        if self.run == Run::Restore
            && (details["complete"] == true
                || details.get("attempt").is_some()
                || details.get("pending").is_some())
        {
            return Err(FailoverError("restore_mutation_unconfirmed"));
        }
        audit::record(&self.pool, self.run, step, details).await
    }

    /// Inserts the pause row unless it exists. `true` when this call paused.
    pub async fn pause(&self, job: MaintenanceJob, reason: &str) -> Result<bool, FailoverError> {
        maintenance::pause(&self.pool, job, reason).await
    }

    /// Deletes the pause row. `true` when this call resumed the job.
    pub async fn resume(&self, job: MaintenanceJob) -> Result<bool, FailoverError> {
        maintenance::resume(&self.pool, job).await
    }

    /// Revokes every live session; returns how many were live.
    pub async fn revoke_all(&self) -> Result<u64, FailoverError> {
        auth::revoke_all(&self.pool).await
    }

    /// Expires every token and scrubs the addresses a restore brings back.
    pub async fn expire_tokens(&self) -> Result<TokensExpired, FailoverError> {
        auth::expire_tokens(&self.pool).await
    }

    /// Restore step 1: the pause rows of [`steps::RESTORE_PAUSES`].
    pub async fn pause_for_restore(
        &self,
        reason: &str,
    ) -> Result<Vec<&'static str>, FailoverError> {
        steps::pause_for_restore(&self.pool, self.run, reason).await
    }

    /// Restore step 3a: `salt_restore_check()`.
    pub async fn salt_check(&self) -> Result<(), FailoverError> {
        steps::salt_check(&self.pool, self.run).await
    }

    /// Restore step 5: sessions, tokens, account deletions, restore letters.
    pub async fn reapply_accounts(
        &self,
        restored_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Reapplied, FailoverError> {
        steps::reapply_accounts(&self.pool, self.run, restored_at).await
    }

    /// Restore step 5a: `export_keys_shred()`.
    pub async fn shred_keys(&self) -> Result<i64, FailoverError> {
        steps::shred_keys(&self.pool, self.run).await
    }

    /// Restore step 6: old letters cancelled, provider calls held.
    pub async fn quarantine(
        &self,
        restore_started_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Quarantined, FailoverError> {
        quarantine::quarantine(&self.pool, self.run, restore_started_at).await
    }

    /// End of restore step 10 with the exit code of `api billing-reconcile`.
    pub async fn release_billing(&self, exit_code: i32) -> Result<BillingRelease, FailoverError> {
        quarantine::release_billing(&self.pool, self.run, exit_code).await
    }

    /// Restore step 11a: the cabinet opens without reports.
    pub async fn open_cabinet(
        &self,
        mode: RestoreMode,
        since: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), FailoverError> {
        steps::open_cabinet(&self.pool, self.run, mode, since).await
    }

    /// Step 16 must have a current verification before touching either store.
    pub async fn require_verified(
        &self,
        since: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), FailoverError> {
        let mut tx = self.pool.begin().await?;
        steps::require_verified(&mut tx, since).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Hold the gate across the journal action. Drop on journal failure.
    pub async fn prepare_release(
        &self,
        since: chrono::DateTime<chrono::Utc>,
    ) -> Result<steps::Release, FailoverError> {
        steps::prepare_release(&self.pool, self.run, since).await
    }

    /// Restore step 16: every pause but unreconciled billing goes.
    pub async fn release(
        &self,
        since: chrono::DateTime<chrono::Utc>,
        journal_resumed: bool,
    ) -> Result<Released, FailoverError> {
        self.prepare_release(since)
            .await?
            .commit(journal_resumed)
            .await
    }

    /// A promote without its copy (ADR-0007 п. 11): every job still in
    /// `deleting.scheduled` purges no sooner than 72 hours from now.
    pub async fn defer_purge(&self) -> Result<u64, FailoverError> {
        reconcile::move_purge_after(&self.pool)
            .await
            .map_err(|reconcile::ReconcileError(code)| FailoverError(code))
    }

    /// `metrilark failover`: how far this operation got. Only a failover
    /// has an operation to read back.
    pub async fn failover_progress(&self) -> Result<FailoverProgress, FailoverError> {
        match self.run {
            Run::Failover(operation) => audit::progress(&self.pool, operation).await,
            Run::Restore => Err(FailoverError("failover_progress_without_operation")),
        }
    }

    /// `restore verify`: the newest step-3a row since the restore began.
    pub async fn salt_step(
        &self,
        since: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<SaltStep>, FailoverError> {
        verify::salt_step(&self.pool, since).await
    }

    /// `restore verify`: `salt_restore_check(opened_at)`; `false` on a refusal.
    pub async fn salt_check_since(
        &self,
        opened_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<bool, FailoverError> {
        verify::salt_since(&self.pool, opened_at).await
    }

    /// `restore verify`: `export_keys_shred(dry_run => true)`.
    pub async fn export_keys_left(&self) -> Result<i64, FailoverError> {
        verify::export_keys_left(&self.pool).await
    }

    /// `restore verify`: the whole deletion registry, as `ch restore
    /// registry` reads it for its ClickHouse pass.
    pub async fn registry_snapshot(
        &self,
    ) -> Result<metrilark_processing::registry::RegistrySnapshot, &'static str> {
        use metrilark_processing::registry::{RegistryError, load_snapshot};
        load_snapshot(&self.pool)
            .await
            .map_err(|error| match error {
                RegistryError::Db(class) => class,
                RegistryError::Timeout => "registry_snapshot_timeout",
                RegistryError::Regress { .. } => "registry_snapshot_regress",
            })
    }

    /// `restore verify`: the numbers of the open registry holds.
    pub async fn open_holds(&self) -> Result<std::collections::BTreeSet<i64>, FailoverError> {
        verify::open_holds(&self.pool).await
    }

    /// `restore verify`: `(project, organization)` of these organizations'
    /// projects in the control plane.
    pub async fn organization_projects(
        &self,
        organizations: &[uuid::Uuid],
    ) -> Result<Vec<(uuid::Uuid, uuid::Uuid)>, FailoverError> {
        verify::organization_projects(&self.pool, organizations).await
    }

    pub async fn begin_verify(
        &self,
        since: chrono::DateTime<chrono::Utc>,
    ) -> Result<verify::Attempt, FailoverError> {
        Ok(verify::begin_verify(&self.pool, self.run, since, false)
            .await?
            .0)
    }

    /// The CLI repeats step 5a atomically with the reservation of step 15.
    pub async fn begin_verify_with_export_keys(
        &self,
        since: chrono::DateTime<chrono::Utc>,
    ) -> Result<(verify::Attempt, crate::restore::verify::Outcome), FailoverError> {
        let (attempt, check) = verify::begin_verify(&self.pool, self.run, since, true).await?;
        Ok((
            attempt,
            check.ok_or(FailoverError("restore_export_check_missing"))?,
        ))
    }

    /// The report belongs only to its own uninterrupted step 15.
    pub async fn record_verify(
        &self,
        attempt: verify::Attempt,
        report: &mut serde_json::Value,
    ) -> Result<(), FailoverError> {
        verify::record_verify(&self.pool, self.run, attempt, report).await
    }

    /// Step 12 `after-replay`: a complete `before_replay` row of this copy
    /// since the restore began.
    pub async fn ch_before_replay_done(
        &self,
        backup_id: &str,
        since: chrono::DateTime<chrono::Utc>,
        copy: &serde_json::Value,
    ) -> Result<bool, FailoverError> {
        let mut connection = self.pool.acquire().await?;
        steps::ch_before_replay_done(&mut connection, backup_id, since, copy).await
    }

    /// Step 12 `before-replay`: a complete `before_replay` of this copy
    /// typed with `started_at`, or written since step 1 of this restore (or
    /// its later step 3a) whatever start time it recorded (`replay_guard`).
    pub async fn ch_replay_already_done(
        &self,
        backup_id: &str,
        started_at: chrono::DateTime<chrono::Utc>,
        copy: &serde_json::Value,
    ) -> Result<bool, FailoverError> {
        let mut tx = self.pool.begin().await?;
        let refused =
            replay_guard::before_replay_refused(&mut tx, backup_id, started_at, copy).await?;
        tx.commit().await?;
        Ok(refused)
    }

    /// `registry reconcile` steps 1–4 (see [`reconcile`]).
    pub async fn reconcile(
        &self,
        history: &dyn metrilark_storage::lifecycle_copy::CopyHistory,
        void_key: &reconcile::VoidKey,
        options: reconcile::ReconcileOptions,
    ) -> Result<reconcile::ReconcileSummary, reconcile::ReconcileError> {
        reconcile::reconcile(&self.pool, history, void_key, options).await
    }

    /// The orphan rule (ADR-0007 п. 4): a project registry entry.
    pub async fn orphan(
        &self,
        project_id: uuid::Uuid,
        organization_id: uuid::Uuid,
    ) -> Result<i64, reconcile::ReconcileError> {
        reconcile::orphan(&self.pool, project_id, organization_id).await
    }

    /// The receiver of `SeedProducer::on_event` for one seed operation:
    /// every event is an `operator_event` `restore.run` row (step `seed`).
    pub fn seed_events(&self, operation_id: uuid::Uuid) -> SeedEventLog {
        SeedEventLog::start(self.pool.clone(), operation_id)
    }

    /// The pool of the crate-private ledger steps (`restore::core`).
    pub(crate) fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }
}

/// A failed step. The class is a static code: a refused grant is
/// `db_permission_denied`, never the statement or its parameters.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("cp_failover step: {0}")]
pub struct FailoverError(pub &'static str);

impl From<sqlx::Error> for FailoverError {
    fn from(error: sqlx::Error) -> Self {
        Self(sqlx_error_class(&error))
    }
}
