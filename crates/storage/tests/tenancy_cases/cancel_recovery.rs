//! Cancellation survives a dropped HTTP task, bounded locks and database faults.
use super::super::{Person, World, rule};
use super::deletion::FakeCopy;
use metrilark_control::plan::StubPlan;
use metrilark_storage::lifecycle_copy::{LifecycleCopy, PutFuture};
use metrilark_storage::tenancy::{DeletionView, PgTenancy, TenancyError};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use uuid::Uuid;

/// Never resolves: storage must impose the five-second PUT budget itself.
#[derive(Debug, Default)]
struct PendingCopy {
    started: Notify,
}
impl LifecycleCopy for PendingCopy {
    fn put<'a>(&'a self, _: &'a str, _: Vec<u8>) -> PutFuture<'a> {
        Box::pin(async move {
            self.started.notify_one();
            std::future::pending().await
        })
    }
}

async fn scheduled(w: &World, label: &str) -> (Person, Uuid, DeletionView) {
    let owner = w.person(label).await;
    let org = w.organization(&owner).await;
    w.step_up(&owner).await;
    let (view, _) = w.request(&owner, org).await.expect("schedule");
    (owner, org, view)
}

async fn pending_cancel(
    w: &World,
    owner: &Person,
    org: Uuid,
) -> JoinHandle<Result<DeletionView, TenancyError>> {
    let tenancy = w.tenancy.clone();
    let digest = owner.digest;
    let copy = Arc::new(PendingCopy::default());
    let worker_copy = copy.clone();
    let request = tokio::spawn(async move {
        tenancy
            .cancel_deletion(
                &digest,
                rule("cancelOrganizationDeletion"),
                org,
                &StubPlan,
                worker_copy,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), copy.started.notified())
        .await
        .expect("cancel reached PUT");
    request
}

async fn wait_for_pending(w: &World, job: Uuid) {
    let ready = async {
        loop {
            let pending: bool = w
                .scalar(
                    "SELECT cancel_pending_at IS NOT NULL FROM public.deletion_job WHERE id=$1",
                    job,
                )
                .await;
            if pending {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(8), ready)
        .await
        .expect("detached cancel recorded recovery");
}

async fn assert_scheduled(w: &World, org: Uuid, job: Uuid, pending: bool) {
    let state: (String, String, bool) = sqlx::query_as(
        "SELECT o.lifecycle_state,j.state,j.cancel_pending_at IS NOT NULL FROM public.organization o JOIN public.deletion_job j ON j.organization_id=o.id WHERE o.id=$1 AND j.id=$2",
    )
    .bind(org)
    .bind(job)
    .fetch_one(&w.db)
    .await
    .expect("scheduled state");
    assert_eq!(
        state,
        (
            "deleting.scheduled".into(),
            "deleting.scheduled".into(),
            pending
        )
    );
    let cancelled: i64 = w.scalar("SELECT count(*) FROM public.lifecycle_event WHERE deletion_job_id=$1 AND event='cancelled'", job).await;
    assert_eq!(
        cancelled, 0,
        "the failed transaction left no cancelled event"
    );
    assert!(
        w.audit(org)
            .await
            .iter()
            .all(|(action, _)| action != "organization.deletion_cancelled")
    );
    let letters: i64 = w.scalar("SELECT count(*) FROM public.notification_outbox WHERE organization_id=$1 AND kind='organization.deletion_cancelled'", org).await;
    assert_eq!(letters, 0, "cancel letters rolled back too");
    if pending {
        let pushed: bool = w.scalar("SELECT purge_after>=now()+interval '71 hours' FROM public.deletion_job WHERE id=$1", job).await;
        assert!(pushed, "recovery pushed the fence at least 72 hours");
    }
}

/// The caller's abort cannot drop the transaction before pending recovery.
pub(crate) async fn aborted_request(w: &World) {
    let (owner, org, view) = scheduled(w, "cancel-abort").await;
    let request = pending_cancel(w, &owner, org).await;
    request.abort();
    assert!(request.await.expect_err("caller aborted").is_cancelled());
    wait_for_pending(w, view.job).await;
    assert_scheduled(w, org, view.job, true).await;
    let shown = w.tenancy.deletion(org).await.expect("deletion resource");
    assert!(shown.cancel_pending_at.is_some());
    w.cancel(&owner, org, &FakeCopy::default())
        .await
        .expect("retry after disconnected caller");
}

/// All three competing operations return the mapped 55P03 before PUT expires.
pub(crate) async fn lock_timeouts(w: &World, api: &sqlx::PgPool) {
    let (owner, org, view) = scheduled(w, "cancel-locks").await;
    let request = pending_cancel(w, &owner, org).await;
    let copy = FakeCopy::default();
    let competing = async {
        tokio::join!(
            w.request(&owner, org),
            w.cancel(&owner, org, &copy),
            w.tenancy.delete_account(&owner.digest),
            raw_lock_timeout(api, org),
        )
    };
    let results = tokio::time::timeout(Duration::from_secs(4), competing).await;
    let finished = tokio::time::timeout(Duration::from_secs(8), request)
        .await
        .expect("PUT budget")
        .expect("request task");
    let (schedule, cancel, delete, code) = results.expect("lock refusal before five-second PUT");
    assert!(
        matches!(schedule, Err(TenancyError::LockTimeout)),
        "{schedule:?}"
    );
    assert!(
        matches!(cancel, Err(TenancyError::LockTimeout)),
        "{cancel:?}"
    );
    assert!(
        matches!(delete, Err(TenancyError::LockTimeout)),
        "{delete:?}"
    );
    assert_eq!(code.as_deref(), Some("55P03"));
    assert!(matches!(finished, Err(TenancyError::CopyUnavailable)));
    assert_scheduled(w, org, view.job, true).await;
}

async fn raw_lock_timeout(api: &sqlx::PgPool, org: Uuid) -> Option<String> {
    let mut tx = api.begin().await.expect("real cp_api transaction");
    sqlx::query("SET LOCAL lock_timeout='100ms'")
        .execute(&mut *tx)
        .await
        .expect("lock budget");
    let failed = sqlx::query("SELECT user_id FROM public.membership WHERE organization_id=$1 AND role='owner' FOR UPDATE")
        .bind(org)
        .fetch_all(&mut *tx)
        .await
        .expect_err("owner locked by pending cancel");
    tx.rollback().await.expect("rollback raw probe");
    failed
        .into_database_error()
        .and_then(|error| error.code().map(|code| code.into_owned()))
}

/// Recovery retries after a transient UPDATE failure, without another request.
pub(crate) async fn recovery_retries_without_request(w: &World) {
    let (owner, org, view) = scheduled(w, "cancel-recovery-fault").await;
    sqlx::query("UPDATE public.deletion_job SET purge_after=now()+interval '2 days' WHERE id=$1")
        .bind(view.job)
        .execute(&w.db)
        .await
        .expect("deadline inside the recovery extension");
    let before = w.tenancy.deletion(org).await.expect("original deadline");
    let fault = Fault::recovery(view.job);
    fault.install(w).await;
    let copy = FakeCopy {
        fail: Some(metrilark_storage::lifecycle_copy::CopyError::Service),
        ..FakeCopy::default()
    };
    // The HTTP-facing call must finish while recovery still cannot succeed.
    let result = tokio::time::timeout(Duration::from_secs(2), w.cancel(&owner, org, &copy)).await;
    let pending: bool = w
        .scalar(
            "SELECT cancel_pending_at IS NOT NULL FROM public.deletion_job WHERE id=$1",
            view.job,
        )
        .await;
    fault.remove(w).await;
    let result = result.expect("first recovery failure releases the response");
    assert!(
        matches!(result, Err(TenancyError::CopyUnavailable)),
        "{result:?}"
    );
    assert!(!pending, "the first recovery attempt failed");
    wait_for_pending(w, view.job).await;
    assert_scheduled(w, org, view.job, true).await;
    let shown = w.tenancy.deletion(org).await.expect("recovered resource");
    assert!(shown.purge_after > before.purge_after);
}

/// A stalled SQL statement releases the caller at the wall-clock deadline.
pub(crate) async fn recovery_deadline(w: &World) {
    let (owner, org, view) = scheduled(w, "cancel-recovery-deadline").await;
    let fault = Fault::stalled_recovery(view.job);
    fault.install(w).await;
    let timeouts = PgTenancy::cancel_recovery_timeouts();
    let result = tokio::time::timeout(
        Duration::from_millis(500),
        w.cancel(&owner, org, &failed_copy()),
    )
    .await;
    fault.remove(w).await;
    let result = result.expect("100ms recovery deadline releases the response before stalled SQL");
    assert!(matches!(result, Err(TenancyError::CopyUnavailable)));
    assert_eq!(PgTenancy::cancel_recovery_timeouts(), timeouts + 1);
    assert_eq!(PgTenancy::cancel_recovery_workers().available_permits(), 31);
    assert_scheduled(w, org, view.job, false).await;
    wait_for_pending(w, view.job).await;
    assert_scheduled(w, org, view.job, true).await;
    assert_eq!(PgTenancy::cancel_recovery_workers().available_permits(), 32);
}

/// Exhaustion emits the alert without waiting for a worker permit or spawning.
pub(crate) async fn recovery_worker_cap(w: &World) {
    let (owner, org, view) = scheduled(w, "cancel-recovery-worker-cap").await;
    let workers = PgTenancy::cancel_recovery_workers();
    let permits = workers.try_acquire_many(32).expect("all workers idle");
    let alerts = PgTenancy::cancel_recovery_cap_reached();
    let fault = Fault::recovery(view.job);
    fault.install(w).await;
    let result = tokio::time::timeout(
        Duration::from_millis(500),
        w.cancel(&owner, org, &failed_copy()),
    )
    .await;
    fault.remove(w).await;
    drop(permits);
    assert!(matches!(
        result.expect("worker exhaustion must not block the response"),
        Err(TenancyError::CopyUnavailable)
    ));
    assert_eq!(PgTenancy::cancel_recovery_cap_reached(), alerts + 1);
    // An incorrectly spawned worker would now mark the job pending.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_scheduled(w, org, view.job, false).await;
    assert_eq!(workers.available_permits(), 32);
}

fn failed_copy() -> FakeCopy {
    FakeCopy {
        fail: Some(metrilark_storage::lifecycle_copy::CopyError::Service),
        ..FakeCopy::default()
    }
}

/// A durable object outlives a failed COMMIT; retry uses a fresh immutable key.
pub(crate) async fn commit_failure(w: &World) {
    let (owner, org, view) = scheduled(w, "cancel-commit-fault").await;
    let fault = Fault::commit(org);
    let copy = FakeCopy::default();
    fault.install(w).await;
    let result = w.cancel(&owner, org, &copy).await;
    fault.remove(w).await;
    assert!(
        matches!(result, Err(TenancyError::CopyUnavailable)),
        "{result:?}"
    );
    assert_scheduled(w, org, view.job, true).await;
    let before = copy.objects.lock().expect("copy objects").clone();
    assert_eq!(before.len(), 1, "PUT succeeded before COMMIT failed");
    assert_eq!(before[0].1["deletion_job_id"], view.job.to_string());
    assert_eq!(before[0].1["event"], "cancelled");
    let retry = w.cancel(&owner, org, &copy).await.expect("retry");
    assert_eq!(retry.state, "active");
    let after = copy.objects.lock().expect("copy objects").clone();
    assert_eq!(after.len(), 2);
    assert_eq!(after[0], before[0], "the original copy was preserved");
    assert_ne!(
        after[0].0, after[1].0,
        "rolled-back sequence is never reused"
    );
}

/// Test-owned UUID-scoped faults, always removed before outcome assertions.
struct Fault {
    name: String,
    table: &'static str,
    trigger: String,
    body: String,
}
impl Fault {
    fn stalled_recovery(job: Uuid) -> Self {
        Self {
            body: format!(
                "IF NEW.id='{job}'::uuid AND NEW.cancel_pending_at IS NOT NULL THEN IF current_setting('statement_timeout') <> '5s' THEN RAISE EXCEPTION 'missing recovery statement timeout'; END IF; PERFORM pg_sleep(0.6); END IF;"
            ),
            ..Self::recovery(job)
        }
    }

    fn recovery(job: Uuid) -> Self {
        let name = format!("test_cancel_recovery_{}", job.simple());
        Self {
            trigger: format!(
                "CREATE TRIGGER {name} BEFORE UPDATE ON public.deletion_job FOR EACH ROW EXECUTE FUNCTION public.{name}()"
            ),
            body: format!(
                "IF NEW.id='{job}'::uuid AND NEW.cancel_pending_at IS NOT NULL THEN RAISE EXCEPTION 'fixture recovery failure'; END IF;"
            ),
            table: "deletion_job",
            name,
        }
    }
    fn commit(org: Uuid) -> Self {
        let name = format!("test_cancel_commit_{}", org.simple());
        Self {
            trigger: format!(
                "CREATE CONSTRAINT TRIGGER {name} AFTER INSERT ON public.audit_event DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION public.{name}()"
            ),
            body: format!(
                "IF NEW.organization_id='{org}'::uuid AND NEW.action='organization.deletion_cancelled' THEN RAISE EXCEPTION 'fixture commit failure'; END IF;"
            ),
            table: "audit_event",
            name,
        }
    }
    async fn install(&self, w: &World) {
        let sql = format!(
            "CREATE FUNCTION public.{}() RETURNS trigger LANGUAGE plpgsql AS $fixture$ BEGIN {} RETURN NEW; END $fixture$; {}",
            self.name, self.body, self.trigger
        );
        // Names and bodies contain only fixture UUIDs and fixed SQL, never input.
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(&w.db)
            .await
            .expect("install owned fault");
    }
    async fn remove(&self, w: &World) {
        let sql = format!(
            "DROP TRIGGER {} ON public.{}; DROP FUNCTION public.{}()",
            self.name, self.table, self.name
        );
        // Names and bodies contain only fixture UUIDs and fixed SQL, never input.
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(&w.db)
            .await
            .expect("remove owned fault");
    }
}
