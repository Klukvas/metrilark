//! Committed session changes must be re-read after waiting for the creator row.
use super::{World, keys, owner_pool, role_pool, settings};
use chrono::{DateTime, Utc};
use metrilark_control::plan::StubPlan;
use metrilark_storage::{auth::PgAuth, tenancy::TenancyError};
use std::time::Duration;

pub(super) async fn committed_expiry_during_lock(absolute: bool) {
    let world = World {
        db: owner_pool().await,
        tenancy: PgAuth::new(&settings("cp_api"))
            .expect("auth")
            .tenancy(keys()),
    };
    let creator = world.person("create-expiry-race").await;
    // Start with both bounds valid at BEGIN; expire just one while B waits.
    let sql = if absolute {
        "SELECT absolute_expires_at FROM public.auth_session WHERE id_hash=$1"
    } else {
        "SELECT idle_expires_at FROM public.auth_session WHERE id_hash=$1"
    };
    let expires: DateTime<Utc> = sqlx::query_scalar(sql)
        .bind(creator.digest.as_bytes().as_slice())
        .fetch_one(&world.db)
        .await
        .expect("initial session lifetime");
    let api = role_pool("cp_api").await;
    let mut lock = api.begin().await.expect("connection A");
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *lock)
        .await
        .expect("blocker pid");
    sqlx::query("SELECT id FROM public.user WHERE id=$1 FOR UPDATE")
        .bind(creator.id)
        .fetch_one(&mut *lock)
        .await
        .expect("lock creator");
    let creation = world.tenancy.create_organization(
        &creator.digest,
        "Expired session must not create",
        &StubPlan,
    );
    tokio::pin!(creation);
    let waiting = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let began: Option<DateTime<Utc>> = sqlx::query_scalar(
                "SELECT a.xact_start FROM pg_catalog.pg_stat_activity a WHERE a.wait_event_type='Lock' AND a.query LIKE '/*cp:tenancy_creator_lock*/%' AND $1=ANY(pg_catalog.pg_blocking_pids(a.pid)) AND EXISTS (SELECT 1 FROM pg_catalog.pg_locks l WHERE l.pid=a.pid AND NOT l.granted)"
            ).bind(blocker).fetch_optional(&world.db).await.expect("actual lock wait");
            if let Some(began) = began {
                assert!(began < expires, "B must BEGIN while the session is valid");
                break;
            }
            tokio::task::yield_now().await;
        }
    });
    tokio::select! {
        result = &mut creation => panic!("creation finished before blocking: {result:?}"),
        result = waiting => if result.is_err() { lock_wait_timeout(&world.db, blocker).await; },
    }
    let sql = if absolute {
        "UPDATE public.auth_session SET absolute_expires_at=to_timestamp(0) WHERE id_hash=$1"
    } else {
        "UPDATE public.auth_session SET idle_expires_at=to_timestamp(0) WHERE id_hash=$1"
    };
    // This autocommit write becomes visible to B's post-lock READ COMMITTED
    // guard, and is expired even against B's fixed transaction now().
    sqlx::query(sql)
        .bind(creator.digest.as_bytes().as_slice())
        .execute(&world.db)
        .await
        .expect("commit session expiry while B waits");
    lock.commit()
        .await
        .expect("release creator after committed expiry");
    let result = tokio::time::timeout(Duration::from_secs(10), &mut creation)
        .await
        .expect("creation released");
    assert!(
        matches!(result, Err(TenancyError::Unauthorized)),
        "{result:?}"
    );
    let active_and_unspent: bool = sqlx::query_scalar(
        "SELECT state='active' AND trial_used_at IS NULL FROM public.user WHERE id=$1",
    )
    .bind(creator.id)
    .fetch_one(&world.db)
    .await
    .expect("active user and unused trial");
    assert!(active_and_unspent);
    for sql in [
        "SELECT count(*) FROM public.organization WHERE created_by=$1",
        "SELECT count(*) FROM public.membership WHERE user_id=$1",
    ] {
        let count: i64 = sqlx::query_scalar(sql)
            .bind(creator.id)
            .fetch_one(&world.db)
            .await
            .expect("no creation side effects");
        assert_eq!(count, 0, "{sql}");
    }
    api.close().await;
    world.db.close().await;
}

/// Include the observed backend state when the bounded synchronization fails.
pub(super) async fn lock_wait_timeout(db: &sqlx::PgPool, blocker: i32) -> ! {
    let activity = tokio::time::timeout(Duration::from_secs(2),
        sqlx::query_as::<_, (i32, Option<String>, Option<String>, Option<String>, Vec<i32>)>(
            "SELECT pid,state,wait_event_type,wait_event,pg_catalog.pg_blocking_pids(pid) FROM pg_catalog.pg_stat_activity WHERE query LIKE '/*cp:tenancy_creator_lock*/%' OR pid=$1"
        ).bind(blocker).fetch_all(db),
    ).await;
    panic!(
        "timed out waiting for tenancy_creator_lock blocked by backend {blocker}; observed (pid,state,wait_type,wait_event,blockers): {activity:?}"
    );
}
