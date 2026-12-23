//! Controlled lock interleavings for lifecycle transitions and account deletion.
use super::super::{Person, World};
use metrilark_control::authz::Role;
use metrilark_storage::tenancy::TenancyError;
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

/// A promotion adds an earlier owner while deleteMe's first snapshot waits.
pub(crate) async fn stale_promoted_owner(w: &World, api: &PgPool) {
    let leaving = w.person("snapshot-viewer").await;
    let owner = w.person("snapshot-owner").await;
    assert!(leaving.id < owner.id, "promoted owner sorts first");
    let org = w.organization(&owner).await;
    let other = w.organization(&owner).await;
    assert!(org < other, "second organization pauses the owner phase");
    w.join(org, &leaving, Role::Viewer).await;
    w.join(other, &leaving, Role::Viewer).await;
    w.step_up(&owner).await;
    w.step_up(&leaving).await;
    stale_owner_round(w, api, &owner, &leaving, org, other).await;
    assert_eq!(w.role_of(org, owner.id).await.as_deref(), Some("owner"));
    assert_eq!(w.role_of(org, leaving.id).await, None);
    assert_eq!(w.role_of(other, leaving.id).await, None);
}

async fn stale_owner_round(
    w: &World,
    api: &PgPool,
    owner: &Person,
    leaving: &Person,
    org: Uuid,
    other: Uuid,
) {
    let mut user_lock = api.begin().await.expect("pause promotion");
    sqlx::query("SELECT id FROM public.user WHERE id=$1 FOR NO KEY UPDATE")
        .bind(leaving.id)
        .fetch_one(&mut *user_lock)
        .await
        .expect("user lock");
    let mut later = api.begin().await.expect("later organization owner");
    sqlx::query("SELECT user_id FROM public.membership WHERE organization_id=$1 AND role='owner' FOR UPDATE")
        .bind(other).fetch_one(&mut *later).await.expect("later owner lock");
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *later)
        .await
        .expect("later owner backend");
    let transfer = retained_transfer_task(w, owner, leaving.id, org);
    waiting(w, "cp:tenancy_authz_bump").await;
    let organization = queue_org_holder(api, org);
    waiting(w, "tenancy105_promoted_org_holder").await;
    let tenancy = w.tenancy.clone();
    let digest = leaving.digest;
    let deletion = tokio::spawn(async move { tenancy.delete_account(&digest).await });
    waiting(w, "cp:tenancy_account_delete").await;
    user_lock.rollback().await.expect("commit promotion");
    transfer.await.expect("transfer task").expect("promotion");
    waiting_on_backend(w, blocker).await;
    let organization = organization.await.expect("organization holder task");
    guard_during_delete(w, owner, org, vec![later, organization], deletion).await;
}

fn retained_transfer_task(
    w: &World,
    owner: &Person,
    user: Uuid,
    org: Uuid,
) -> tokio::task::JoinHandle<Result<Vec<metrilark_storage::tenancy::MemberView>, TenancyError>> {
    let tenancy = w.tenancy.clone();
    let digest = owner.digest;
    tokio::spawn(async move {
        tenancy
            .transfer_ownership(
                &digest,
                super::super::rule("transferOwnership"),
                org,
                user,
                true,
            )
            .await
    })
}

async fn waiting_on_backend(w: &World, blocker: i32) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let found: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_stat_activity WHERE query LIKE '%cp:tenancy_account_delete%' AND ($1=ANY(pg_catalog.pg_blocking_pids(pid)) OR wait_event='PgSleep'))",
            )
            .bind(blocker).fetch_one(&w.db).await.expect("blocker observer");
            if found {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("deleteMe reached the later owner");
}

/// Own viewer rows must follow owner locks even when their UUID sorts first.
pub(crate) async fn viewer_membership_order(w: &World, api: &PgPool) {
    let leaving = w.person("older-viewer").await;
    let owner = w.person("newer-owner").await;
    assert!(
        leaving.id < owner.id,
        "fixture exercises reverse UUID order"
    );
    let org = w.organization(&owner).await;
    w.join(org, &leaving, Role::Viewer).await;
    w.step_up(&owner).await;
    w.step_up(&leaving).await;
    transfer_before_target(w, api, &owner, &leaving, org).await;
    assert_eq!(w.role_of(org, owner.id).await.as_deref(), Some("owner"));
    assert_eq!(w.role_of(org, leaving.id).await, None);
    let state: String = w
        .scalar("SELECT state FROM public.user WHERE id=$1", leaving.id)
        .await;
    assert_eq!(state, "deleted");
}

async fn transfer_before_target(
    w: &World,
    api: &PgPool,
    owner: &Person,
    leaving: &Person,
    org: Uuid,
) {
    let holder = queue_org_holder(api, org).await.expect("holder task");
    let tenancy = w.tenancy.clone();
    let digest = owner.digest;
    let user = leaving.id;
    let transfer = tokio::spawn(async move {
        tenancy
            .transfer_ownership(
                &digest,
                super::super::rule("transferOwnership"),
                org,
                user,
                true,
            )
            .await
    });
    waiting(w, "cp:tenancy_org_state_lock").await;
    let tenancy = w.tenancy.clone();
    let digest = leaving.digest;
    let deletion = tokio::spawn(async move { tenancy.delete_account(&digest).await });
    waiting(w, "cp:tenancy_account_delete").await;
    holder
        .rollback()
        .await
        .expect("allow transfer to lock target");
    tokio::time::timeout(Duration::from_secs(5), async {
        transfer
            .await
            .expect("transfer task")
            .expect("transfer without membership lock inversion");
        deletion
            .await
            .expect("deleteMe task")
            .expect("deleteMe with another owner");
    })
    .await
    .expect("both operations finish");
}

/// Wait for PostgreSQL to confirm that the other operation reached its row lock.
async fn waiting(w: &World, marker: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let found: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_stat_activity WHERE state='active' AND (wait_event_type='Lock' OR wait_event='PgSleep') AND query LIKE $1)",
            )
            .bind(format!("%{marker}%"))
            .fetch_one(&w.db)
            .await
            .expect("lock observer");
            if found {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("operation reaches its row lock");
}

/// A viewer promoted with the old owner retained can delete their account.
pub(crate) async fn retained_owner_promotion(w: &World, api: &PgPool) {
    for _ in 0..10 {
        let owner = w.person("retained-owner").await;
        let leaving = w.person("promoted-leaving").await;
        let org = w.organization(&owner).await;
        w.join(org, &leaving, Role::Viewer).await;
        w.step_up(&owner).await;
        w.step_up(&leaving).await;
        retained_owner_round(w, api, &owner, &leaving, org).await;
        assert_eq!(w.role_of(org, owner.id).await.as_deref(), Some("owner"));
        assert_eq!(w.role_of(org, leaving.id).await, None);
        let state: String = w
            .scalar("SELECT state FROM public.user WHERE id=$1", leaving.id)
            .await;
        assert_eq!(state, "deleted");
    }
}

async fn retained_owner_round(
    w: &World,
    api: &PgPool,
    owner: &Person,
    leaving: &Person,
    org: Uuid,
) {
    let mut user_lock = api.begin().await.expect("pause transfer at authz bump");
    sqlx::query("SELECT id FROM public.user WHERE id=$1 FOR NO KEY UPDATE")
        .bind(leaving.id)
        .fetch_one(&mut *user_lock)
        .await
        .expect("user lock");
    let tenancy = w.tenancy.clone();
    let digest = owner.digest;
    let user = leaving.id;
    let transfer = tokio::spawn(async move {
        tenancy
            .transfer_ownership(
                &digest,
                super::super::rule("transferOwnership"),
                org,
                user,
                true,
            )
            .await
    });
    waiting(w, "cp:tenancy_authz_bump").await;
    // Queue an organization holder ahead of deleteMe. After promotion commits,
    // this lets a fresh tenancy guard lock both owners while deleteMe waits.
    let holder = queue_org_holder(api, org);
    waiting(w, "tenancy105_promoted_org_holder").await;
    let tenancy = w.tenancy.clone();
    let digest = leaving.digest;
    let deletion = tokio::spawn(async move { tenancy.delete_account(&digest).await });
    waiting(w, "cp:tenancy_account_delete").await;
    user_lock
        .rollback()
        .await
        .expect("allow transfer to commit");
    transfer
        .await
        .expect("transfer task")
        .expect("retained-owner transfer");
    let holder = holder.await.expect("holder task");
    guard_during_delete(w, owner, org, vec![holder], deletion).await;
}

fn queue_org_holder(
    api: &PgPool,
    org: Uuid,
) -> tokio::task::JoinHandle<sqlx::Transaction<'static, sqlx::Postgres>> {
    let pool = api.clone();
    tokio::spawn(async move {
        let mut tx = pool.begin().await.expect("organization holder");
        sqlx::query("/*tenancy105_promoted_org_holder*/ SELECT id FROM public.organization WHERE id=$1 FOR UPDATE")
            .bind(org).fetch_one(&mut *tx).await.expect("organization lock");
        tx
    })
}

async fn guard_during_delete(
    w: &World,
    owner: &Person,
    org: Uuid,
    holders: Vec<sqlx::Transaction<'static, sqlx::Postgres>>,
    deletion: tokio::task::JoinHandle<Result<(), TenancyError>>,
) {
    let tenancy = w.tenancy.clone();
    let digest = owner.digest;
    let guard = tokio::spawn(async move {
        tenancy
            .rename_organization(
                &digest,
                super::super::rule("updateOrganization"),
                org,
                "After promotion",
            )
            .await
    });
    // It can wait either on owner rows (correct order) or on the organization
    // (the old inversion). No sleeps decide which operation wins the locks.
    waiting(w, "cp:tenancy_o").await;
    for holder in holders {
        holder.rollback().await.expect("release lock holder");
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        deletion
            .await
            .expect("deleteMe task")
            .expect("deleteMe with another owner");
        guard
            .await
            .expect("guard task")
            .expect("guard without deadlock or lock timeout");
    })
    .await
    .expect("both operations finish");
}

/// Both transitions must wait for users before taking the shared sequence lock.
pub(crate) async fn user_before_sequence(w: &World, api: &PgPool) {
    for cancel in [false, true] {
        let owner = w.person("sequence-owner").await;
        let shared = w.person("sequence-shared").await;
        let org = w.organization(&owner).await;
        w.join(org, &shared, Role::Viewer).await;
        let job: Option<Uuid> = if cancel {
            Some(
                sqlx::query_scalar(
                    "SELECT deletion_job_id FROM public.lifecycle_schedule('organization',$1,$2)",
                )
                .bind(org)
                .bind(owner.id)
                .fetch_one(api)
                .await
                .expect("schedule"),
            )
        } else {
            None
        };
        transition_waits_for_user(w, api, shared.id, org, owner.id, job).await;
        let state: String = w
            .scalar(
                "SELECT lifecycle_state FROM public.organization WHERE id=$1",
                org,
            )
            .await;
        assert_eq!(
            state,
            if cancel {
                "active"
            } else {
                "deleting.scheduled"
            }
        );
    }
}

async fn transition_waits_for_user(
    w: &World,
    api: &PgPool,
    shared: Uuid,
    org: Uuid,
    owner: Uuid,
    job: Option<Uuid>,
) {
    let mut holder = api.begin().await.expect("holder");
    sqlx::query("SELECT id FROM public.user WHERE id=$1 FOR NO KEY UPDATE")
        .bind(shared)
        .fetch_one(&mut *holder)
        .await
        .expect("user lock");
    let pool = api.clone();
    let transition = tokio::spawn(async move {
        if let Some(job) = job {
            sqlx::query("/*tenancy105_sequence_wait*/ SELECT public.lifecycle_cancel($1,$2)")
                .bind(job)
                .bind(owner)
                .execute(&pool)
                .await
        } else {
            sqlx::query("/*tenancy105_sequence_wait*/ SELECT * FROM public.lifecycle_schedule('organization',$1,$2)")
                .bind(org).bind(owner).execute(&pool).await
        }
    });
    waiting(w, "tenancy105_sequence_wait").await;
    // This mirrors account deletion: it already owns a user and then needs seq.
    let event =
        sqlx::query("SELECT pg_advisory_xact_lock(1296389196::bigint)").execute(&mut *holder);
    tokio::time::timeout(Duration::from_secs(5), event)
        .await
        .expect("sequence allocation does not cycle")
        .expect("lifecycle event");
    holder.commit().await.expect("release user");
    transition
        .await
        .expect("transition task")
        .expect("transition");
}

/// The user starts as viewer, then becomes sole owner while deletion waits.
pub(crate) async fn transfer_before_delete(w: &World, api: &PgPool) {
    let owner = w.person("account-transfer-owner").await;
    let leaving = w.person("account-transfer-leaving").await;
    let org = w.organization(&owner).await;
    w.join(org, &leaving, Role::Viewer).await;
    w.step_up(&leaving).await;
    let mut transfer = api.begin().await.expect("transfer");
    sqlx::query("SELECT user_id FROM public.membership WHERE organization_id=$1 AND role='owner' ORDER BY user_id FOR UPDATE")
        .bind(org).fetch_all(&mut *transfer).await.expect("owner lock");
    sqlx::query("SELECT id FROM public.organization WHERE id=$1 FOR UPDATE")
        .bind(org)
        .fetch_one(&mut *transfer)
        .await
        .expect("organization lock");
    let tenancy = w.tenancy.clone();
    let digest = leaving.digest;
    let deletion = tokio::spawn(async move { tenancy.delete_account(&digest).await });
    waiting(w, "cp:tenancy_account_delete").await;
    sqlx::query("UPDATE public.membership SET role=CASE WHEN user_id=$2 THEN 'owner' ELSE 'admin' END WHERE organization_id=$1")
        .bind(org).bind(leaving.id).execute(&mut *transfer).await.expect("transfer roles");
    transfer.commit().await.expect("transfer committed");
    match deletion.await.expect("deletion task") {
        Err(TenancyError::SoleOwner(orgs)) => assert_eq!(orgs, [org]),
        other => panic!("transferred owner must get sole_owner: {other:?}"),
    }
    assert_eq!(w.role_of(org, leaving.id).await.as_deref(), Some("owner"));
    let state: String = w
        .scalar("SELECT state FROM public.user WHERE id=$1", leaving.id)
        .await;
    assert_eq!(state, "active");
}

/// Early account-letter FK locks used to make two co-owners delete in a cycle.
pub(crate) async fn concurrent_account_delete(w: &World) {
    for _ in 0..5 {
        let a = w.person("account-race-a").await;
        let b = w.person("account-race-b").await;
        let org = w.organization(&a).await;
        w.join(org, &b, Role::Owner).await;
        w.step_up(&a).await;
        w.step_up(&b).await;
        let (left, right) = tokio::join!(
            w.tenancy.delete_account(&a.digest),
            w.tenancy.delete_account(&b.digest),
        );
        assert_eq!(usize::from(left.is_ok()) + usize::from(right.is_ok()), 1);
        let error = left.err().or_else(|| right.err()).expect("one refusal");
        assert!(
            matches!(error, TenancyError::SoleOwner(ref orgs) if orgs == &[org]),
            "{error:?}"
        );
        let owners: i64 = w
            .scalar(
                "SELECT count(*) FROM public.membership WHERE organization_id=$1 AND role='owner'",
                org,
            )
            .await;
        assert_eq!(owners, 1);
    }
}

/// A project cannot resume keys while the parent organization is deleting.
pub(crate) async fn project_cancel_requires_active_parent(w: &World, api: &PgPool) {
    let owner = w.person("project-cancel-owner").await;
    let org = w.organization(&owner).await;
    let project: Uuid = sqlx::query_scalar("INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Site','UTC') RETURNING id")
        .bind(org).fetch_one(&w.db).await.expect("project");
    let job: Uuid = sqlx::query_scalar(
        "SELECT deletion_job_id FROM public.lifecycle_schedule('project',$1,$2)",
    )
    .bind(project)
    .bind(owner.id)
    .fetch_one(api)
    .await
    .expect("project schedule");
    sqlx::query("SELECT * FROM public.lifecycle_schedule('organization',$1,$2)")
        .bind(org)
        .bind(owner.id)
        .execute(api)
        .await
        .expect("organization schedule");
    let error = sqlx::query("SELECT public.lifecycle_cancel($1,$2)")
        .bind(job)
        .bind(owner.id)
        .execute(api)
        .await
        .expect_err("parent blocks cancel");
    let code = error
        .into_database_error()
        .and_then(|e| e.code().map(|c| c.into_owned()));
    assert_eq!(code.as_deref(), Some("MLK01"));
    let state: String = w
        .scalar(
            "SELECT lifecycle_state FROM public.project WHERE id=$1",
            project,
        )
        .await;
    assert_eq!(state, "deleting.scheduled");
    let cancelled: i64 = w.scalar("SELECT count(*) FROM public.lifecycle_event WHERE deletion_job_id=$1 AND event='cancelled'", job).await;
    assert_eq!(cancelled, 0);
}
