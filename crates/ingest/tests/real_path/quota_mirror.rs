//! Full sampler publications: bounded batches, confirmed-image heartbeat, isolation.
use super::fixture::{Ingest, Tenant, event_id};
use super::http::Key;
use super::{event, send};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use std::time::{Duration, Instant};
use uuid::Uuid;

// Own heartbeat id (suite default is `real-path-shared` in fixture.rs) so this
// scenario's flush row is not confused with other tests; the shared default
// keeps the product 16-row / 7-day `quota_mirror_flush` cap from being burned
// by a fresh UUID on every `Ingest::start`.
const INSTANCE: &str = "real-quota-mirror";

async fn heartbeat(admin: &PgPool) -> Option<DateTime<Utc>> {
    sqlx::query_scalar("SELECT flushed_at FROM public.quota_mirror_flush WHERE instance_id=$1")
        .bind(INSTANCE)
        .fetch_optional(admin)
        .await
        .expect("mirror heartbeat")
}

async fn mirrored(admin: &PgPool, project: Uuid) -> Option<(Vec<String>, i32, DateTime<Utc>)> {
    sqlx::query_as("SELECT s.stop_state,s.seeded_epoch,s.mirrored_at FROM public.quota_state s JOIN public.quota_state_project p USING(organization_id,window_start) WHERE p.project_id=$1 AND (p.prod_accepted,p.prod_billable,p.trusted_billable,p.bot,p.staging,p.diagnostic)=(1,1,1,0,0,0)")
        .bind(project).fetch_optional(admin).await.expect("six project counters and state")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/ingest_real_path.py"]
async fn binary_mirror_splits_over_2500_states_then_confirmed_snapshot_sends_empty_heartbeat() {
    let tenant = Tenant::new().await;
    let mut setup = tenant
        .admin
        .begin()
        .await
        .expect("bulk fixture transaction");
    let organizations: Vec<Uuid> = sqlx::query_scalar("INSERT INTO public.organization(name,created_by,trial_eligible) SELECT 'Mirror batch fixture',$1,true FROM generate_series(1,2501) RETURNING id")
        .bind(tenant.user).fetch_all(&mut *setup).await.expect("2501 real CP organizations");
    sqlx::query("INSERT INTO public.membership(organization_id,user_id,role) SELECT o,$2,'owner' FROM unnest($1::uuid[]) o")
        .bind(&organizations).bind(tenant.user).execute(&mut *setup).await.expect("initial owner for every organization");
    // The real trial trigger makes the same plan rows the product consumes.
    sqlx::query("UPDATE public.organization SET trial_started_at=date_trunc('hour',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' WHERE id=ANY($1)")
        .bind(&organizations).execute(&mut *setup).await.expect("trial windows and plan versions");
    setup
        .commit()
        .await
        .expect("organizations and owners commit together");
    let ingest = Ingest::configured(&[("METRILARK__JOURNAL_SAMPLER__INSTANCE_ID", INSTANCE)]).await;
    let accepted = send(
        &ingest,
        Key::Backend(&tenant.backend_secret),
        event(&event_id("mirror"), "purchase"),
    )
    .await;
    assert_eq!(accepted.status, 202, "{}", accepted.body);

    let deadline = Instant::now() + Duration::from_secs(120);
    let state = loop {
        let states: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM public.quota_state WHERE organization_id=ANY($1)",
        )
        .bind(&organizations)
        .fetch_one(&tenant.admin)
        .await
        .expect("bounded batches persisted");
        if let Some(state) = mirrored(&tenant.admin, tenant.project).await
            && states == 2501
        {
            break state;
        }
        assert!(
            Instant::now() < deadline,
            "mirror did not persist both tables and all 2501 organizations: {states}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    assert!(state.0.is_empty(), "one accepted event is below every stop");
    let journal_epoch: i32 = sqlx::query_scalar("SELECT epoch FROM journal.journal_meta")
        .fetch_one(&super::fixture::journal_admin().await)
        .await
        .expect("published epoch");
    assert_eq!(state.1, journal_epoch);
    // A nonempty successful SQL call also updates flushed_at. Only start the
    // unchanged-image assertion after every bounded batch has committed.
    let complete_image: Vec<(Uuid, DateTime<Utc>)> = sqlx::query_as(
        "SELECT organization_id,mirrored_at FROM public.quota_state WHERE organization_id=ANY($1) ORDER BY organization_id",
    ).bind(&organizations).fetch_all(&tenant.admin).await.expect("complete state image");
    assert_eq!(complete_image.len(), 2501);
    let before = heartbeat(&tenant.admin)
        .await
        .expect("nonempty flush heartbeat");
    let heartbeat_deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if heartbeat(&tenant.admin)
            .await
            .is_some_and(|after| after > before)
        {
            break;
        }
        assert!(
            Instant::now() < heartbeat_deadline,
            "fully confirmed unchanged snapshot did not send empty heartbeat"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let after_image: Vec<(Uuid, DateTime<Utc>)> = sqlx::query_as(
        "SELECT organization_id,mirrored_at FROM public.quota_state WHERE organization_id=ANY($1) ORDER BY organization_id",
    ).bind(&organizations).fetch_all(&tenant.admin).await.expect("unchanged full state image");
    assert_eq!(
        after_image, complete_image,
        "all 2501 organizations retain mirrored_at: heartbeat follows complete confirmation"
    );
    assert_eq!(
        mirrored(&tenant.admin, tenant.project).await,
        Some(state),
        "unchanged state and six project counters retain mirrored_at"
    );
    ingest.stop();
    // Remove only this test's bulk rows so later product fixtures stay small.
    let mut cleanup = tenant
        .admin
        .begin()
        .await
        .expect("bulk cleanup transaction");
    for statement in [
        "DELETE FROM public.quota_state WHERE organization_id=ANY($1)",
        "DELETE FROM public.plan_version WHERE organization_id=ANY($1)",
        "DELETE FROM public.membership WHERE organization_id=ANY($1)",
        "DELETE FROM public.organization WHERE id=ANY($1)",
    ] {
        sqlx::query(statement)
            .bind(&organizations)
            .execute(&mut *cleanup)
            .await
            .expect("bulk fixture cleanup");
    }
    cleanup
        .commit()
        .await
        .expect("bulk organizations and memberships removed together");
}

/// Exercise the production rollback-and-isolate path, rather than a codec helper.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/ingest_real_path.py"]
async fn binary_mirror_counter_regression_isolated_from_other_organizations() {
    let rejected = Tenant::new().await;
    let healthy = Tenant::new().await;
    let ingest = Ingest::configured(&[(
        "METRILARK__JOURNAL_SAMPLER__INSTANCE_ID",
        "mirror-isolation",
    )])
    .await;
    for tenant in [&rejected, &healthy] {
        let accepted = send(
            &ingest,
            Key::Backend(&tenant.backend_secret),
            event(&event_id("mirror-isolation"), "purchase"),
        )
        .await;
        assert_eq!(accepted.status, 202, "{}", accepted.body);
    }
    let count = |project| {
        let admin = healthy.admin.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT prod_billable FROM public.quota_state_project WHERE project_id=$1 ORDER BY window_start DESC LIMIT 1")
            .bind(project).fetch_optional(&admin).await.expect("actual CP mirror")
        }
    };
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let initial: i64 = sqlx::query_scalar("SELECT count(*) FROM public.quota_state_project WHERE project_id=ANY($1) AND prod_billable=1")
            .bind(vec![rejected.project,healthy.project]).fetch_one(&healthy.admin).await.unwrap();
        if initial == 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "initial mirror did not reach both organizations"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Simulate a CP mirror ahead of this journal in the same epoch. The
    // installed function rejects this organization's next image with 22023.
    sqlx::query("UPDATE public.quota_state_project SET prod_accepted=100,prod_billable=100,trusted_billable=100 WHERE project_id=$1")
        .bind(rejected.project).execute(&rejected.admin).await.unwrap();
    for tenant in [&rejected, &healthy] {
        let accepted = send(
            &ingest,
            Key::Backend(&tenant.backend_secret),
            event(&event_id("mirror-isolation-next"), "purchase"),
        )
        .await;
        assert_eq!(accepted.status, 202, "{}", accepted.body);
    }
    loop {
        if count(healthy.project).await == Some(2) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "one CP counter regression blocked an unrelated organization"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        count(rejected.project).await,
        Some(100),
        "rejected counter regression rolls back"
    );
    ingest.stop();
    // The shared real-path fixture runs tests serially. Restore only the
    // deliberately injected counters so this rejection cannot poison the next
    // test's full-snapshot confirmation/empty-heartbeat prerequisite.
    sqlx::query("UPDATE public.quota_state_project SET prod_accepted=2,prod_billable=2,trusted_billable=2 WHERE project_id=$1")
        .bind(rejected.project).execute(&rejected.admin).await.expect("restore this fixture's injected regression");
}
