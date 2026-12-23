//! Organization deletion before the fence (ADR-0007 п. 2, 3, 11): request,
//! the resource, cancel with its synchronous copy, and «keep data». Every
//! transition is a 1-05 function from `cp_api`; this module never writes
//! `lifecycle_state` itself. Purging the data is 4-06.
use super::audit::{self, Action};
use super::guard::{Guard, commit, enter, lifecycle_timeout};
use super::letters::{self, Letter};
use super::{PgTenancy, TenancyError};
use crate::auth::transaction::Tx;
use crate::lifecycle_copy::{CopyEvent, LifecycleCopy};
use chrono::{DateTime, Duration, Utc};
use metrilark_control::authz::Rule;
use metrilark_control::plan::{PlanInterface, SubscriptionCall};
use metrilark_identity::{SessionDigest, SessionKeys};
use sqlx::Error;
use std::num::NonZeroUsize;
use std::sync::{Arc, OnceLock};
use tokio::sync::Semaphore;
use uuid::Uuid;

/// The live data is gone at most this long after the fence (ADR-0007 п. 13).
const LIVE_PURGE_AFTER_FENCE: Duration = Duration::hours(48);
/// The last backup holding the data expires this long after the purge.
const BACKUPS_AFTER_PURGE: Duration = Duration::days(35);
/// Wall-clock budget includes acquiring a connection, BEGIN, SQL and COMMIT.
pub(super) const CANCEL_RECOVERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Shared across every pool and tenancy instance in this process.
const CANCEL_RECOVERY_WORKERS: usize = 32;
static RECOVERY_WORKERS: OnceLock<Semaphore> = OnceLock::new();
#[cfg(feature = "test-hooks")]
static RECOVERY_CAP_REACHED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "test-hooks")]
static RECOVERY_TIMEOUTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Six recovery attempts in total; exponential waits stay below the 30 s cap.
pub(super) const CANCEL_RECOVERY_DELAYS: [std::time::Duration; 5] = [
    std::time::Duration::from_secs(1),
    std::time::Duration::from_secs(2),
    std::time::Duration::from_secs(4),
    std::time::Duration::from_secs(8),
    std::time::Duration::from_secs(16),
];

/// The deletion resource (OpenAPI `Deletion`). The two deadlines are
/// computed from the job, never stored (data-model `deletion_job`, m-19).
#[derive(Debug, Clone)]
pub struct DeletionView {
    pub job: Uuid,
    pub organization: Uuid,
    pub state: String,
    pub requested_at: DateTime<Utc>,
    /// None for `system` (auto-deletion of an unpaid organization).
    pub requested_by: Option<super::audit::AuditActor>,
    pub purge_after: DateTime<Utc>,
    pub cancel_pending_at: Option<DateTime<Utc>>,
    pub fenced_at: Option<DateTime<Utc>>,
    pub purged_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}
impl DeletionView {
    pub fn live_purge_deadline(&self) -> Option<DateTime<Utc>> {
        self.fenced_at.map(|at| at + LIVE_PURGE_AFTER_FENCE)
    }
    pub fn backups_expire_by(&self) -> Option<DateTime<Utc>> {
        self.purged_at.map(|at| at + BACKUPS_AFTER_PURGE)
    }
}

/// Whether a request created the deletion (202) or found it (200).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Requested {
    Created,
    Existing,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CancelRecoveryWorkerConfigError {
    #[error("cancel recovery worker limit {0} exceeds the semaphore maximum")]
    TooLarge(usize),
    #[error("cancel recovery workers are already initialized")]
    AlreadyInitialized,
}

fn configure_workers(
    workers: &OnceLock<Semaphore>,
    limit: NonZeroUsize,
) -> Result<(), CancelRecoveryWorkerConfigError> {
    if limit.get() > Semaphore::MAX_PERMITS {
        return Err(CancelRecoveryWorkerConfigError::TooLarge(limit.get()));
    }
    workers
        .set(Semaphore::new(limit.get()))
        .map_err(|_| CancelRecoveryWorkerConfigError::AlreadyInitialized)
}

fn recovery_workers() -> &'static Semaphore {
    RECOVERY_WORKERS.get_or_init(|| Semaphore::new(CANCEL_RECOVERY_WORKERS))
}

impl PgTenancy {
    /// Configure the process-wide cap before the first recovery worker or test probe.
    /// Otherwise the cap defaults to 32. Reconfiguration cannot split the pool.
    pub fn configure_cancel_recovery_workers(
        limit: NonZeroUsize,
    ) -> Result<(), CancelRecoveryWorkerConfigError> {
        configure_workers(&RECOVERY_WORKERS, limit)
    }

    /// Override only this instance's wall-clock budget for recovery fault tests.
    #[cfg(feature = "test-hooks")]
    pub fn with_cancel_recovery_timeout(self, timeout: std::time::Duration) -> Self {
        Self {
            cancel_recovery_timeout: timeout,
            ..self
        }
    }

    /// Reserve the actual process-wide worker pool in isolated fault tests.
    #[cfg(feature = "test-hooks")]
    pub fn cancel_recovery_workers() -> &'static Semaphore {
        recovery_workers()
    }

    /// Observes the same branch that emits the worker-cap alert.
    #[cfg(feature = "test-hooks")]
    pub fn cancel_recovery_cap_reached() -> usize {
        RECOVERY_CAP_REACHED.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Observes wall-clock timeouts independently of PostgreSQL errors.
    #[cfg(feature = "test-hooks")]
    pub fn cancel_recovery_timeouts() -> usize {
        RECOVERY_TIMEOUTS.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Keep recovery fault tests fast without changing another instance's policy.
    #[cfg(feature = "test-hooks")]
    pub fn with_cancel_recovery_delays(self, delays: [std::time::Duration; 5]) -> Self {
        Self {
            cancel_recovery_delays: delays,
            ..self
        }
    }

    /// `GET …/deletion`: the open job, or 404 when the organization is not in deletion.
    pub async fn deletion(&self, organization: Uuid) -> Result<DeletionView, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let view = current(&mut tx, organization).await?;
        tx.commit().await.map_err(TenancyError::db)?;
        view.ok_or(TenancyError::NotFound)
    }

    /// Owner with a fresh step-up, a repeat included. Pending invitations are
    /// revoked and owners and admins get a letter in the same transaction.
    pub async fn request_deletion(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        plan: &dyn PlanInterface,
    ) -> Result<(DeletionView, Requested), TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        lifecycle_timeout(&mut tx).await?;
        let guard = enter(&mut tx, digest, rule, organization, None).await?;
        if let Some(view) = current(&mut tx, organization).await? {
            guard.step_up(true)?;
            return Ok((view, Requested::Existing));
        }
        guard.step_up(rule.needs_step_up(None, None))?;
        schedule(&mut tx, organization, Some(guard.caller)).await?;
        self.after_schedule(&mut tx, &guard, organization, plan)
            .await?;
        let view = current(&mut tx, organization).await?;
        commit(tx).await?;
        Ok((view.ok_or(TenancyError::Unavailable)?, Requested::Created))
    }

    async fn after_schedule(
        &self,
        tx: &mut Tx<'_>,
        guard: &Guard,
        organization: Uuid,
        plan: &dyn PlanInterface,
    ) -> Result<(), TenancyError> {
        for invitation in super::revoke_pending_for_organization(tx, organization).await? {
            let action = Action::InvitationRevoked;
            audit::record(tx, organization, guard.caller, action, invitation).await?;
        }
        // lifecycle_schedule itself sets the job's subscription flag and the
        // provider_outbox row for a live renewing subscription (4-04 S4).
        let trial = sqlx::query!(
            "/*cp:tenancy_org_trial*/ SELECT trial_eligible FROM public.organization WHERE id=$1",
            organization
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(TenancyError::db)?
        .trial_eligible;
        plan.on_deletion_requested(plan.standing(trial));
        letters::queue_to_managers(tx, &self.keys, Letter::DeletionScheduled, organization).await
    }

    /// Owner, no step-up. COMMIT happens only after the `cancelled` object is
    /// in the copy; otherwise the cancel rolls back, a second transaction
    /// marks it pending and pushes the fence 72 h away, and the caller gets 503.
    pub async fn cancel_deletion(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        plan: &dyn PlanInterface,
        copy: Arc<dyn LifecycleCopy>,
    ) -> Result<DeletionView, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        lifecycle_timeout(&mut tx).await?;
        let guard = enter(&mut tx, digest, rule, organization, None).await?;
        let view = current(&mut tx, organization)
            .await?
            .ok_or(TenancyError::InvalidLifecycleState)?;
        guard.step_up(rule.needs_step_up(None, None))?;
        let seq = sqlx::query!(
            "/*cp:tenancy_deletion_cancel*/ SELECT public.lifecycle_cancel($1,$2) AS lifecycle_seq",
            view.job,
            guard.caller
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(lifecycle_error)?
        .lifecycle_seq
        .ok_or(TenancyError::Unavailable)?;
        let event = self
            .prepare_cancel(&mut tx, &view, organization, seq, plan)
            .await?;
        let tenancy = self.clone();
        // Dropping the request drops only the handle, never the PUT/COMMIT/recovery.
        tokio::spawn(async move {
            tenancy
                .finish_cancel(tx, view, guard.caller, event, copy)
                .await
        })
        .await
        .map_err(|error| {
            let code = if error.is_panic() {
                "lifecycle_cancel_task_panicked"
            } else {
                "lifecycle_cancel_task_cancelled"
            };
            // A panic payload may carry arbitrary text: the code alone is logged.
            tracing::error!(target: "metrilark_storage::tenancy", code, "cancel task failed");
            TenancyError::CopyUnavailable
        })?
    }

    async fn prepare_cancel(
        &self,
        tx: &mut Tx<'_>,
        view: &DeletionView,
        organization: Uuid,
        seq: i64,
        plan: &dyn PlanInterface,
    ) -> Result<CopyEvent, TenancyError> {
        let event = cancelled_event(tx, view.job, seq).await?;
        let flag = sqlx::query!("/*cp:tenancy_deletion_flag*/ SELECT subscription_cancel_by_deletion FROM public.deletion_job WHERE id=$1",view.job).fetch_one(&mut **tx).await.map_err(TenancyError::db)?.subscription_cancel_by_deletion;
        if plan.on_deletion_cancelled(flag) == SubscriptionCall::Resume {
            queue_resume(tx, organization, view.job).await?;
        }
        letters::queue_to_managers(tx, &self.keys, Letter::DeletionCancelled, organization).await?;
        Ok(event)
    }

    async fn finish_cancel(
        &self,
        tx: Tx<'static>,
        view: DeletionView,
        actor: Uuid,
        event: CopyEvent,
        copy: Arc<dyn LifecycleCopy>,
    ) -> Result<DeletionView, TenancyError> {
        let copied = put_cancelled(copy.as_ref(), &event).await;
        if copied {
            if commit(tx).await.is_ok() {
                return Ok(DeletionView {
                    state: "active".into(),
                    cancel_pending_at: None,
                    ..view
                });
            }
            // The immutable copy survives an uncertain COMMIT. The runner replays it.
        } else if let Err(error) = tx.rollback().await {
            TenancyError::db(error);
        }
        if !self.try_cancel_recovery(view.job, actor, 1).await {
            // The response waits for the first attempt only. Dropping either
            // request handle must not abandon the remaining recovery attempts.
            self.spawn_cancel_recovery(view.job, actor);
        }
        Err(TenancyError::CopyUnavailable)
    }

    async fn try_cancel_recovery(&self, job: Uuid, actor: Uuid, attempt: usize) -> bool {
        let result =
            tokio::time::timeout(self.cancel_recovery_timeout, self.cancel_failed(job, actor))
                .await;
        match result {
            Ok(Ok(())) => true,
            Ok(Err(error)) => {
                tracing::warn!(target: "metrilark_storage::tenancy", code = "lifecycle_cancel_pending_retry_failed", %job, attempt, %error, "cancel recovery attempt failed");
                false
            }
            Err(error) => {
                #[cfg(feature = "test-hooks")]
                RECOVERY_TIMEOUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tracing::warn!(target: "metrilark_storage::tenancy", code = "lifecycle_cancel_pending_retry_timeout", %job, attempt, %error, "cancel recovery attempt exceeded its deadline");
                false
            }
        }
    }

    fn spawn_cancel_recovery(&self, job: Uuid, actor: Uuid) {
        let permit = match recovery_workers().try_acquire() {
            Ok(permit) => permit,
            Err(error) => {
                #[cfg(feature = "test-hooks")]
                RECOVERY_CAP_REACHED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tracing::error!(target: "metrilark_storage::tenancy", code = "lifecycle_cancel_pending_worker_cap_reached", %job, %error, "cancel recovery worker cap reached");
                return;
            }
        };
        let tenancy = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            tenancy.retry_cancel_recovery(job, actor).await;
        });
    }

    async fn retry_cancel_recovery(self, job: Uuid, actor: Uuid) {
        for (index, delay) in self.cancel_recovery_delays.into_iter().enumerate() {
            tokio::time::sleep(delay).await;
            if self.try_cancel_recovery(job, actor, index + 2).await {
                return;
            }
        }
        tracing::error!(target: "metrilark_storage::tenancy", code = "lifecycle_cancel_pending_failed", %job, "cancel recovery exhausted its attempts");
    }

    async fn cancel_failed(&self, job: Uuid, actor: Uuid) -> Result<(), TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        lifecycle_timeout(&mut tx).await?;
        sqlx::query!(
            "/*cp:tenancy_cancel_recovery_statement_timeout*/ SET LOCAL statement_timeout = '5s'"
        )
        .execute(&mut *tx)
        .await
        .map_err(TenancyError::db)?;
        sqlx::query!(
            "/*cp:tenancy_deletion_cancel_failed*/ SELECT public.lifecycle_cancel_failed($1,$2)",
            job,
            actor
        )
        .execute(&mut *tx)
        .await
        .map_err(lifecycle_error)?;
        tx.commit().await.map_err(TenancyError::db)
    }
}

async fn put_cancelled(copy: &dyn LifecycleCopy, event: &CopyEvent) -> bool {
    let key = event.key();
    let result = tokio::time::timeout(
        crate::lifecycle_copy::PUT_BUDGET,
        copy.put(&key, event.body()),
    )
    .await;
    let code = match result {
        Ok(Ok(())) => return true,
        Ok(Err(error)) => error.code(),
        Err(_) => "lifecycle_copy_outcome_unknown",
    };
    tracing::warn!(target: "metrilark_storage::tenancy", code, "lifecycle copy write failed");
    false
}

/// `lifecycle_schedule` of the organization: by its owner, or by the system
/// (`None`, ADR-0007 п. 15) after the function's own recheck of the unpaid
/// cycle, which refuses with `MLK01` (`InvalidLifecycleState`).
async fn schedule(
    tx: &mut Tx<'_>,
    organization: Uuid,
    actor: Option<Uuid>,
) -> Result<(), TenancyError> {
    sqlx::query!("/*cp:tenancy_deletion_schedule*/ SELECT deletion_job_id,lifecycle_seq,purge_after FROM public.lifecycle_schedule('organization',$1,$2)",organization,actor).fetch_one(&mut **tx).await.map_err(lifecycle_error)?;
    Ok(())
}

/// The system auto-deletion of an unpaid organization, in the caller's
/// transaction (4-04 S10): the function sets the state, the job, its audit
/// entry and the subscription's cancel; pending invitations are revoked and
/// every owner gets the letter, as with an owner's request (ADR-0007 п. 15).
pub(crate) async fn schedule_unpaid(
    tx: &mut Tx<'_>,
    keys: &SessionKeys,
    organization: Uuid,
) -> Result<(), TenancyError> {
    schedule(tx, organization, None).await?;
    for invitation in super::revoke_pending_for_organization(tx, organization).await? {
        audit::record_system(tx, organization, Action::InvitationRevoked, invitation).await?;
    }
    letters::queue_to_owners(tx, keys, Letter::AutoDeletionScheduled, organization).await
}

/// The event the cancel just wrote, as the copy stores it.
async fn cancelled_event(tx: &mut Tx<'_>, job: Uuid, seq: i64) -> Result<CopyEvent, TenancyError> {
    let row=sqlx::query!("/*cp:tenancy_lifecycle_event*/ SELECT target_kind,target_id,event,at FROM public.lifecycle_event WHERE lifecycle_seq=$1",seq).fetch_one(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(CopyEvent {
        lifecycle_seq: seq,
        deletion_job_id: Some(job),
        target_kind: row.target_kind,
        target_id: row.target_id,
        event: row.event,
        at: row.at,
    })
}

/// The open organization job, with its initiator as the API may show them.
async fn current(
    tx: &mut Tx<'_>,
    organization: Uuid,
) -> Result<Option<DeletionView>, TenancyError> {
    let row=sqlx::query!("/*cp:tenancy_deletion_current*/ SELECT id,state,requested_at,requested_by,purge_after,cancel_pending_at,fenced_at,purged_at,completed_at FROM public.deletion_job WHERE kind='organization' AND organization_id=$1 AND state NOT IN ('deleted','cancelled')",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    let Some(row) = row else { return Ok(None) };
    let ids: Vec<Uuid> = row.requested_by.into_iter().collect();
    let people = super::members::people(tx, &ids).await?;
    let requested_by = row.requested_by.map(|id| {
        let person = people.get(&id);
        super::audit::AuditActor {
            user_id: id,
            name: person.and_then(|p| p.name.clone()),
            deleted: person.is_none_or(|p| p.tombstone),
        }
    });
    Ok(Some(DeletionView {
        job: row.id,
        organization,
        state: row.state,
        requested_at: row.requested_at,
        requested_by,
        purge_after: row.purge_after,
        cancel_pending_at: row.cancel_pending_at,
        fenced_at: row.fenced_at,
        purged_at: row.purged_at,
        completed_at: row.completed_at,
    }))
}

/// The 1-05 functions refuse with their own SQLSTATEs; anything else is an
/// outage. `sole_owner` names the blocking organizations after the code word.
pub(crate) fn lifecycle_error(error: Error) -> TenancyError {
    if let Error::Database(database) = &error {
        match database.code().as_deref() {
            Some("MLK01") => return TenancyError::InvalidLifecycleState,
            Some("MLK02") => return TenancyError::DeletionNotCancellable,
            Some("MLK03") => return TenancyError::SoleOwner(blocking(database.message())),
            _ => {}
        }
    }
    TenancyError::db(error)
}

fn blocking(message: &str) -> Vec<Uuid> {
    message
        .strip_prefix("sole_owner ")
        .unwrap_or_default()
        .split(',')
        .filter_map(|id| id.parse().ok())
        .collect()
}

/// The `resume` that undoes the deletion's own `cancel_at_period_end`
/// (ADR-0007 п. 6, N3-13), queued in the cancel's transaction and sent by
/// the provider outbox after its COMMIT. A subscription without a provider
/// reference has nothing to resume at the provider.
async fn queue_resume(tx: &mut Tx<'_>, organization: Uuid, job: Uuid) -> Result<(), TenancyError> {
    let row=sqlx::query!("/*cp:tenancy_deletion_subscription_ref*/ SELECT provider,provider_ref FROM public.subscription WHERE organization_id=$1",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    let Some((provider, provider_ref)) = row.and_then(|row| row.provider.zip(row.provider_ref))
    else {
        return Ok(());
    };
    sqlx::query!("/*cp:tenancy_deletion_resume*/ INSERT INTO public.provider_outbox (organization_id,deletion_job_id,kind,provider,provider_ref) VALUES ($1,$2,'resume',$3,$4)",organization,job,provider,provider_ref).execute(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_worker_limit_is_configured_once_without_splitting_the_pool() {
        let workers = OnceLock::new();
        configure_workers(&workers, NonZeroUsize::new(2).expect("positive")).expect("configure");
        let pool = workers.get().expect("initialized");
        let permits = pool.try_acquire_many(2).expect("configured cap");
        assert!(pool.try_acquire().is_err());
        assert_eq!(
            configure_workers(&workers, NonZeroUsize::new(3).expect("positive")),
            Err(CancelRecoveryWorkerConfigError::AlreadyInitialized)
        );
        drop(permits);
        assert_eq!(pool.available_permits(), 2);
    }

    #[test]
    fn recovery_worker_limit_rejects_oversized_capacity_without_initializing() {
        let workers = OnceLock::new();
        let limit = Semaphore::MAX_PERMITS + 1;
        assert_eq!(
            configure_workers(&workers, NonZeroUsize::new(limit).expect("positive")),
            Err(CancelRecoveryWorkerConfigError::TooLarge(limit))
        );
        assert!(workers.get().is_none());
    }

    fn view(fenced: Option<DateTime<Utc>>, purged: Option<DateTime<Utc>>) -> DeletionView {
        let at = DateTime::from_timestamp(1_800_000_000, 0).expect("time");
        DeletionView {
            job: Uuid::nil(),
            organization: Uuid::nil(),
            state: "deleting.scheduled".into(),
            requested_at: at,
            requested_by: None,
            purge_after: at + Duration::days(7),
            cancel_pending_at: None,
            fenced_at: fenced,
            purged_at: purged,
            completed_at: None,
        }
    }

    #[test]
    fn sole_owner_lists_the_blocking_organizations() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        assert_eq!(blocking(&format!("sole_owner {a},{b}")), [a, b]);
        assert!(blocking("something else").is_empty());
    }

    #[test]
    fn deadlines_are_null_until_their_moment_is_known() {
        let at = DateTime::from_timestamp(1_800_000_000, 0).expect("time");
        let scheduled = view(None, None);
        assert_eq!(scheduled.live_purge_deadline(), None);
        assert_eq!(scheduled.backups_expire_by(), None);
        let purged = view(Some(at), Some(at + Duration::hours(20)));
        assert_eq!(purged.live_purge_deadline(), Some(at + Duration::hours(48)));
        assert_eq!(
            purged.backups_expire_by(),
            Some(at + Duration::hours(20) + Duration::days(35))
        );
    }
}
