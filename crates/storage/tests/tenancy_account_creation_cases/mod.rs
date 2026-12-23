//! Reverse F-2: an uncommitted creation owns the user before deleteMe starts.
use super::{World, keys, owner_pool, role_pool, settings};
use metrilark_storage::{auth::PgAuth, tenancy::TenancyError};
use sqlx::{PgPool, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

pub(super) async fn creation_before_deletion() {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    let creator = world.person("create-before-delete").await;
    world.step_up(&creator).await;
    let api = role_pool("cp_api").await;
    let mut creation = api.begin().await.expect("creation on A");
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *creation)
        .await
        .expect("creator backend");
    // Same first write lock as create_organization; pause before inserting
    // anything, so B's pre-lock owner checks cannot see the future owner.
    sqlx::query(
        "/*cp:tenancy_creator_lock*/ SELECT trial_used_at FROM public.user WHERE id=$1 FOR UPDATE",
    )
    .bind(creator.id)
    .fetch_one(&mut *creation)
    .await
    .expect("lock creator on A");
    let deletion = world.tenancy.delete_account(&creator.digest);
    tokio::pin!(deletion);
    tokio::select! {
        result = &mut deletion => panic!("deletion finished before waiting on U: {result:?}"),
        () = wait_for_deletion(&world.db, blocker) => {},
    }
    let organization = finish_creation(&mut creation, creator.id).await;
    creation.commit().await.expect("commit creation on A");
    let result = deletion.await;
    cancel_notifications(&world, creator.id).await;
    assert!(
        matches!(&result, Err(TenancyError::SoleOwner(orgs)) if orgs == &[organization]),
        "new owner must keep their account: {result:?}"
    );
    let intact: bool = sqlx::query_scalar("SELECT state='active' AND email IS NOT NULL AND trial_used_at IS NOT NULL FROM public.user WHERE id=$1")
        .bind(creator.id).fetch_one(&world.db).await.expect("creator still active");
    assert!(intact);
    assert_eq!(
        world.role_of(organization, creator.id).await.as_deref(),
        Some("owner")
    );
    let active: bool =
        sqlx::query_scalar("SELECT lifecycle_state='active' FROM public.organization WHERE id=$1")
            .bind(organization)
            .fetch_one(&world.db)
            .await
            .expect("organization exists");
    assert!(active);
    for sql in [
        "SELECT count(*) FROM public.deletion_registry WHERE user_id=$1",
        "SELECT count(*) FROM public.notification_outbox WHERE user_id=$1 AND kind='account.deleted'",
        "SELECT count(*) FROM public.audit_event WHERE actor_user_id=$1 AND action='member.removed'",
        "SELECT count(*) FROM public.lifecycle_event WHERE target_kind='user' AND target_id=$1",
    ] {
        assert_eq!(world.scalar::<i64>(sql, creator.id).await, 0, "{sql}");
    }
    let session: i64 =
        sqlx::query_scalar("SELECT count(*) FROM public.auth_session WHERE id_hash=$1")
            .bind(creator.digest.as_bytes().as_slice())
            .fetch_one(&world.db)
            .await
            .expect("session survives refusal");
    assert_eq!(session, 1);
    api.close().await;
    world.db.close().await;
}

/// Also clean up before assertions on broken code that unexpectedly deletes U.
/// Keep the rows so assertions about deletion side effects still detect them.
pub(super) async fn cancel_notifications(world: &World, user: Uuid) {
    sqlx::query("UPDATE public.notification_outbox SET state='cancelled' WHERE user_id=$1 AND state IN ('pending','deferred','sending')")
        .bind(user).execute(&world.db).await.expect("cancel owned race notifications");
}

/// Autocommit avoids A's cached statistics snapshot. Both predicates prove
/// actual lock waiting, rather than using elapsed time as synchronization.
async fn wait_for_deletion(db: &PgPool, blocker: i32) {
    let waiting = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_stat_activity a WHERE a.wait_event_type='Lock' AND a.query LIKE '/*cp:tenancy_account_delete*/%' AND $1=ANY(pg_catalog.pg_blocking_pids(a.pid)) AND EXISTS (SELECT 1 FROM pg_catalog.pg_locks l WHERE l.pid=a.pid AND NOT l.granted))"
            ).bind(blocker).fetch_one(db).await.expect("autocommit lock observer");
            if blocked {
                break;
            }
            tokio::task::yield_now().await;
        }
    });
    if waiting.await.is_err() {
        let activity = sqlx::query_as::<_, (i32, Option<String>, Option<String>, Vec<i32>)>(
            "SELECT pid,state,wait_event,pg_catalog.pg_blocking_pids(pid) FROM pg_catalog.pg_stat_activity WHERE query LIKE '/*cp:tenancy_account_delete*/%' OR pid=$1"
        ).bind(blocker).fetch_all(db).await;
        panic!("deleteMe did not wait on user backend {blocker}: {activity:?}");
    }
}

/// The post-lock writes of create_organization for a fresh, trial-eligible U.
/// A manual transaction gives the same seam as the deletion-first F-2 test.
async fn finish_creation(tx: &mut Transaction<'_, Postgres>, creator: Uuid) -> Uuid {
    let organization: Uuid = sqlx::query_scalar("INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Created while deleteMe waits',$1,true) RETURNING id")
        .bind(creator).fetch_one(&mut **tx).await.expect("insert organization");
    sqlx::query("UPDATE public.user SET trial_used_at=now() WHERE id=$1")
        .bind(creator)
        .execute(&mut **tx)
        .await
        .expect("spend trial");
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(organization)
    .bind(creator)
    .execute(&mut **tx)
    .await
    .expect("insert owner");
    sqlx::query("UPDATE public.user SET authz_version=authz_version+1 WHERE id=$1")
        .bind(creator)
        .execute(&mut **tx)
        .await
        .expect("bump creator");
    sqlx::query("INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id,details) VALUES ($1,'user',$2,'organization.created','organization',$1,'{}')")
        .bind(organization).bind(creator).execute(&mut **tx).await.expect("audit creation");
    organization
}
