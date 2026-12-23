//! Organization deletion before the fence (ticket 1-05 B), on real roles: the
//! 1-05 functions from cp_api, the copy behind its trait, the plan stub.
use super::super::{Person, World, rule};
use metrilark_control::authz::{Denial, Role};
use metrilark_control::plan::{PlanInterface, Standing, StubPlan, SubscriptionCall};
use metrilark_storage::lifecycle_copy::{CopyError, LifecycleCopy, PutFuture};
use metrilark_storage::tenancy::{DeletionView, Requested, TenancyError};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Records every object; fails each PUT with `fail` when set.
#[derive(Debug, Default, Clone)]
pub(crate) struct FakeCopy {
    pub objects: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    pub fail: Option<CopyError>,
}
impl LifecycleCopy for FakeCopy {
    fn put<'a>(&'a self, key: &'a str, body: Vec<u8>) -> PutFuture<'a> {
        Box::pin(async move {
            if let Some(error) = self.fail {
                return Err(error);
            }
            let body = serde_json::from_slice(&body).expect("json body");
            self.objects
                .lock()
                .expect("lock")
                .push((key.to_owned(), body));
            Ok(())
        })
    }
}

/// The stub plan, remembering what the deletion asked of the subscription.
#[derive(Debug, Default)]
pub(crate) struct RecordingPlan {
    pub calls: Mutex<Vec<SubscriptionCall>>,
}
impl PlanInterface for RecordingPlan {
    fn standing_for_new_organization(&self, trial_used: bool) -> Standing {
        StubPlan.standing_for_new_organization(trial_used)
    }
    fn standing(&self, trial_eligible: bool) -> Standing {
        StubPlan.standing(trial_eligible)
    }
    fn invitations_per_day(&self, standing: Standing) -> u32 {
        StubPlan.invitations_per_day(standing)
    }
    fn on_deletion_requested(&self, standing: Standing) -> SubscriptionCall {
        let call = StubPlan.on_deletion_requested(standing);
        self.calls.lock().expect("lock").push(call);
        call
    }
    fn on_deletion_cancelled(&self, flag: bool) -> SubscriptionCall {
        let call = StubPlan.on_deletion_cancelled(flag);
        self.calls.lock().expect("lock").push(call);
        call
    }
}

impl World {
    pub async fn request(
        &self,
        who: &Person,
        org: Uuid,
    ) -> Result<(DeletionView, Requested), TenancyError> {
        let rule = rule("requestOrganizationDeletion");
        self.tenancy
            .request_deletion(&who.digest, rule, org, &StubPlan)
            .await
    }
    pub async fn cancel(
        &self,
        who: &Person,
        org: Uuid,
        copy: &FakeCopy,
    ) -> Result<DeletionView, TenancyError> {
        let rule = rule("cancelOrganizationDeletion");
        self.tenancy
            .cancel_deletion(&who.digest, rule, org, &StubPlan, Arc::new(copy.clone()))
            .await
    }
    pub async fn scalar<T>(&self, sql: &'static str, id: Uuid) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        sqlx::query_scalar(sql)
            .bind(id)
            .fetch_one(&self.db)
            .await
            .expect("scalar")
    }
}

async fn invite(w: &World, org: Uuid) {
    let sql = "INSERT INTO public.invitation (organization_id,email,email_canonical,role,invited_by) SELECT $1,'pending@example.test','pending@example.test','viewer',created_by FROM public.organization WHERE id=$1";
    sqlx::query(sql)
        .bind(org)
        .execute(&w.db)
        .await
        .expect("invitation");
}

/// Request → resource → repeat → freeze → cancel, with letters, audit, the
/// copy object and the plan left alone.
pub(crate) async fn request_get_cancel(w: &World) {
    let owner = w.person("del-owner").await;
    let admin = w.person("del-admin").await;
    let viewer = w.person("del-viewer").await;
    let org = w.organization(&owner).await;
    w.join(org, &admin, Role::Admin).await;
    w.join(org, &viewer, Role::Viewer).await;
    invite(w, org).await;
    assert!(matches!(
        w.request(&owner, org).await,
        Err(TenancyError::ReauthenticationRequired)
    ));
    assert!(matches!(
        w.tenancy.deletion(org).await,
        Err(TenancyError::NotFound)
    ));
    let before = w.authz_version(viewer.id).await;
    w.step_up(&owner).await;
    let (view, requested) = w.request(&owner, org).await.expect("request");
    assert_eq!(
        (requested, view.state.as_str()),
        (Requested::Created, "deleting.scheduled")
    );
    assert_eq!(
        view.requested_by.as_ref().map(|a| a.user_id),
        Some(owner.id)
    );
    assert!(view.purge_after > view.requested_at + chrono::Duration::days(6));
    assert_eq!(
        (view.live_purge_deadline(), view.backups_expire_by()),
        (None, None)
    );
    assert_eq!(w.authz_version(viewer.id).await, before + 1);
    let (again, repeated) = w.request(&owner, org).await.expect("repeat");
    assert_eq!((repeated, again.job), (Requested::Existing, view.job));
    assert_eq!(w.tenancy.deletion(org).await.expect("get").job, view.job);
    scheduled_effects(w, org, [&owner, &admin, &viewer]).await;
    cancel_writes_the_copy(w, org, view, &owner, &admin).await;
}

/// Invitations revoked, letters to owners and admins only, membership frozen.
async fn scheduled_effects(w: &World, org: Uuid, [owner, admin, viewer]: [&Person; 3]) {
    let pending: i64 = w
        .scalar(
            "SELECT count(*) FROM public.invitation WHERE organization_id=$1 AND state='pending'",
            org,
        )
        .await;
    assert_eq!(pending, 0, "pending invitations are revoked");
    for (who, letters) in [(owner, 1), (admin, 1), (viewer, 0)] {
        let kinds = w.letters(org, who.id).await;
        let sent = kinds
            .iter()
            .filter(|(k, _)| k == "organization.deletion_scheduled")
            .count();
        assert_eq!(sent, letters, "deletion letters to owners and admins only");
    }
    let frozen = w.acting(owner, org).set(viewer.id, Role::Admin).await;
    assert!(matches!(
        frozen,
        Err(TenancyError::Denied(Denial::OrganizationDeleting))
    ));
}

async fn cancel_writes_the_copy(
    w: &World,
    org: Uuid,
    view: DeletionView,
    owner: &Person,
    admin: &Person,
) {
    let copy = FakeCopy::default();
    let plan = RecordingPlan::default();
    let rule = rule("cancelOrganizationDeletion");
    let cancelled = w
        .tenancy
        .cancel_deletion(&admin.digest, rule, org, &plan, Arc::new(copy.clone()))
        .await;
    assert!(matches!(
        cancelled,
        Err(TenancyError::Denied(Denial::InsufficientRole(Role::Owner)))
    ));
    let back = w
        .tenancy
        .cancel_deletion(&owner.digest, rule, org, &plan, Arc::new(copy.clone()))
        .await
        .expect("cancel");
    assert_eq!(back.state, "active");
    assert_eq!(
        *plan.calls.lock().expect("lock"),
        [SubscriptionCall::Untouched],
        "no flag, no resume"
    );
    copy_object(w, &copy, view.job).await;
    let state: String = w
        .scalar(
            "SELECT lifecycle_state FROM public.organization WHERE id=$1",
            org,
        )
        .await;
    assert_eq!(state, "active");
    let actions: Vec<String> = w.audit(org).await.into_iter().map(|(a, _)| a).collect();
    assert!(actions.ends_with(&["organization.deletion_cancelled".to_owned()]));
    assert!(actions.contains(&"organization.deletion_requested".to_owned()));
    assert!(actions.contains(&"invitation.revoked".to_owned()));
    assert!(matches!(
        w.cancel(owner, org, &copy).await,
        Err(TenancyError::InvalidLifecycleState)
    ));
}

/// One `lifecycle/{seq}-{job}-cancelled.json` object with identifiers only.
async fn copy_object(w: &World, copy: &FakeCopy, job: Uuid) {
    let seq: i64 = w
        .scalar(
            "SELECT lifecycle_seq FROM public.deletion_job WHERE id=$1",
            job,
        )
        .await;
    let objects = copy.objects.lock().expect("lock").clone();
    assert_eq!(objects.len(), 1);
    assert_eq!(
        objects[0].0,
        format!("lifecycle/{seq}-{}-cancelled.json", job)
    );
    let body = objects[0].1.as_object().expect("object");
    let mut keys: Vec<_> = body.keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        ["at", "deletion_job_id", "event", "lifecycle_seq", "target"]
    );
}

/// A PUT that fails or whose outcome is unknown: the cancel rolls back, the
/// fence moves at least 72 h away, and the caller is told to retry.
pub(crate) async fn copy_failure(w: &World) {
    let owner = w.person("copy-owner").await;
    let org = w.organization(&owner).await;
    w.step_up(&owner).await;
    let (view, _) = w.request(&owner, org).await.expect("request");
    for error in [
        CopyError::OutcomeUnknown,
        CopyError::Service,
        CopyError::Unreachable,
    ] {
        let failing = FakeCopy {
            fail: Some(error),
            ..FakeCopy::default()
        };
        let result = w.cancel(&owner, org, &failing).await;
        assert!(
            matches!(result, Err(TenancyError::CopyUnavailable)),
            "{error:?}"
        );
    }
    let state: String = w
        .scalar(
            "SELECT lifecycle_state FROM public.organization WHERE id=$1",
            org,
        )
        .await;
    assert_eq!(
        state, "deleting.scheduled",
        "nothing of the cancel committed"
    );
    let pending: bool = w.scalar("SELECT cancel_pending_at IS NOT NULL AND purge_after>=now()+interval '71 hours' FROM public.deletion_job WHERE id=$1", view.job).await;
    assert!(pending);
    let events: i64 = w.scalar("SELECT count(*) FROM public.lifecycle_event WHERE deletion_job_id=$1 AND event='cancelled'", view.job).await;
    assert_eq!(events, 0);
    let shown = w.tenancy.deletion(org).await.expect("get");
    assert!(shown.cancel_pending_at.is_some());
    let ok = FakeCopy::default();
    w.cancel(&owner, org, &ok).await.expect("retry succeeds");
    let cleared: bool = w
        .scalar(
            "SELECT cancel_pending_at IS NULL FROM public.deletion_job WHERE id=$1",
            view.job,
        )
        .await;
    assert!(cleared);
}

/// After the fence, or past `purge_after`, a cancel is refused; neither a
/// repeated request nor a fenced job writes anything to the copy.
pub(crate) async fn not_cancellable(w: &World) {
    let owner = w.person("fence-owner").await;
    let org = w.organization(&owner).await;
    w.step_up(&owner).await;
    let (view, _) = w.request(&owner, org).await.expect("request");
    let copy = FakeCopy::default();
    let late = "UPDATE public.deletion_job SET purge_after=now()-interval '1 minute' WHERE id=$1";
    sqlx::query(late)
        .bind(view.job)
        .execute(&w.db)
        .await
        .expect("late");
    assert!(matches!(
        w.cancel(&owner, org, &copy).await,
        Err(TenancyError::DeletionNotCancellable)
    ));
    let fence = "UPDATE public.deletion_job SET state='deleting.fenced',fenced_at=now(),purge_after=now()+interval '1 day' WHERE id=$1";
    sqlx::query(fence)
        .bind(view.job)
        .execute(&w.db)
        .await
        .expect("fence");
    assert!(matches!(
        w.cancel(&owner, org, &copy).await,
        Err(TenancyError::DeletionNotCancellable)
    ));
    let shown = w.tenancy.deletion(org).await.expect("get");
    assert!(shown.live_purge_deadline().is_some() && shown.backups_expire_by().is_none());
    assert!(copy.objects.lock().expect("lock").is_empty());
}

/// Role × operation and IDOR for the four deletion operations.
pub(crate) async fn matrix(w: &World) {
    let owner = w.person("dm-owner").await;
    let admin = w.person("dm-admin").await;
    let viewer = w.person("dm-viewer").await;
    let outsider = w.person("dm-outsider").await;
    let org = w.organization(&owner).await;
    let foreign = w.organization(&outsider).await;
    w.join(org, &admin, Role::Admin).await;
    w.join(org, &viewer, Role::Viewer).await;
    for who in [&owner, &admin, &viewer, &outsider] {
        w.step_up(who).await;
    }
    let low = Err(Denial::InsufficientRole(Role::Owner));
    let keep = |who: &Person, org: Uuid| {
        let digest = who.digest;
        async move {
            w.tenancy
                .keep_data(&digest, rule("keepOrganizationData"), org)
                .await
                .map(|_| ())
        }
    };
    for (who, expected) in [
        (&admin, low),
        (&viewer, low),
        (&outsider, Err(Denial::NotMember)),
    ] {
        assert_eq!(super::outcome(w.request(who, org).await), expected);
        assert_eq!(super::outcome(keep(who, org).await), expected);
        assert_eq!(
            super::outcome(w.cancel(who, org, &FakeCopy::default()).await.map(|_| ())),
            expected
        );
    }
    owner_side(w, &owner, [&admin, &viewer], org, foreign).await;
}

/// The owner on a foreign organization, «keep data», and the deletion
/// resource staying open to every member while the rest is frozen.
async fn owner_side(w: &World, owner: &Person, others: [&Person; 2], org: Uuid, foreign: Uuid) {
    let keep = |org: Uuid| async move {
        let rule = rule("keepOrganizationData");
        w.tenancy
            .keep_data(&owner.digest, rule, org)
            .await
            .map(|_| ())
    };
    assert_eq!(
        super::outcome(w.request(owner, foreign).await),
        Err(Denial::NotMember)
    );
    assert_eq!(
        super::outcome(w.cancel(owner, foreign, &FakeCopy::default()).await),
        Err(Denial::NotMember)
    );
    for who in [owner, others[0], others[1]] {
        assert_eq!(
            super::outcome(w.acting(who, org).read("getOrganizationDeletion").await),
            Ok(())
        );
    }
    let foreign_read = w
        .acting(owner, foreign)
        .read("getOrganizationDeletion")
        .await;
    assert_eq!(super::outcome(foreign_read), Err(Denial::NotMember));
    keep(org).await.expect("keep data");
    let kept: bool = w
        .scalar(
            "SELECT data_kept_at IS NOT NULL FROM public.organization WHERE id=$1",
            org,
        )
        .await;
    assert!(kept);
    w.request(owner, org).await.expect("request");
    assert_eq!(
        super::outcome(keep(org).await),
        Err(Denial::OrganizationDeleting)
    );
    for who in [owner, others[0], others[1]] {
        assert!(
            w.acting(who, org)
                .read("getOrganizationDeletion")
                .await
                .is_ok(),
            "open while deleting"
        );
    }
}

/// A transition from a role other than cp_api fails the session_user guard,
/// and two direct schedules of one organization refuse the second.
pub(crate) async fn functions_only_from_api(w: &World, api: &sqlx::PgPool) {
    let owner = w.person("fn-owner").await;
    let org = w.organization(&owner).await;
    let schedule = "SELECT deletion_job_id FROM public.lifecycle_schedule('organization',$1,$2)";
    let denied = sqlx::query(schedule)
        .bind(org)
        .bind(owner.id)
        .fetch_one(&w.db)
        .await;
    let message = denied
        .expect_err("superuser session is no cp_api")
        .to_string();
    assert!(
        message.contains("unauthorized function caller"),
        "{message}"
    );
    let job: Uuid = sqlx::query_scalar(schedule)
        .bind(org)
        .bind(owner.id)
        .fetch_one(api)
        .await
        .expect("schedule");
    let twice = sqlx::query(schedule)
        .bind(org)
        .bind(owner.id)
        .fetch_one(api)
        .await;
    let code = twice
        .expect_err("second schedule")
        .into_database_error()
        .and_then(|e| e.code().map(|c| c.into_owned()));
    assert_eq!(code.as_deref(), Some("MLK01"), "invalid_lifecycle_state");
    let update = "UPDATE public.organization SET lifecycle_state='active' WHERE id=$1";
    assert!(
        sqlx::query(update).bind(org).execute(api).await.is_err(),
        "no direct UPDATE of lifecycle_state"
    );
    let state: String = w
        .scalar("SELECT state FROM public.deletion_job WHERE id=$1", job)
        .await;
    assert_eq!(state, "deleting.scheduled");
}

/// The real client against the owned Garage of auth_ci.py: a cancel commits
/// after its object is in the bucket. auth_ci.py then reads the bucket back.
pub(crate) async fn garage_cancel(w: &World) {
    use metrilark_storage::lifecycle_copy::{S3Copy, S3CopySettings};
    let var = |name: &str| std::env::var(name).expect("Garage fixture variable");
    let copy = S3Copy::new(S3CopySettings {
        endpoint: var("METRILARK_COPY_TEST_ENDPOINT"),
        bucket: var("METRILARK_COPY_TEST_BUCKET"),
        region: "garage".into(),
        path_style: true,
        access_key_id: var("METRILARK_COPY_TEST_KEY_ID").into(),
        secret_access_key: var("METRILARK_COPY_TEST_SECRET").into(),
    })
    .expect("client");
    let owner = w.person("garage-owner").await;
    let org = w.organization(&owner).await;
    w.step_up(&owner).await;
    w.request(&owner, org).await.expect("request");
    let rule = rule("cancelOrganizationDeletion");
    let done = w
        .tenancy
        .cancel_deletion(&owner.digest, rule, org, &StubPlan, Arc::new(copy))
        .await;
    assert_eq!(done.expect("cancel through Garage").state, "active");
}
