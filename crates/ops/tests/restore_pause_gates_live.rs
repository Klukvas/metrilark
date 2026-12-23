//! 4-07 migration review: two gates that hold only during a restore pause.
//! `ledger_archive_load` refuses without the `all` row (55000), and the
//! ownerless exception of `membership_owner_check` applies only while the
//! deletion runner stands (`all` or `deletion_runner`). Live migrated control plane, as `reconcile_seq_floor_live`.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;
// Shared with the cli reconcile test; this file uses part of it.
#[allow(dead_code)]
#[path = "../../cli/tests/reconcile_live/seed.rs"]
mod seed;

use chrono::Utc;
use fixture::Database;
use sqlx::PgPool;
use uuid::Uuid;

fn sqlstate(error: &sqlx::Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .map(|code| code.into_owned())
}

async fn pause(db: &PgPool, job: &str) {
    sqlx::query("INSERT INTO public.maintenance_pause (job,reason) VALUES ($1,'gate test')")
        .bind(job)
        .execute(db)
        .await
        .expect("pause");
}

async fn archive(pool: &PgPool) -> Result<(i64, i64), sqlx::Error> {
    sqlx::query_as(
        "SELECT inserted,skipped FROM public.ledger_archive_load('ledger/2026-01-01.json',decode(repeat('ab',32),'hex'),'[]'::jsonb)",
    )
    .fetch_one(pool)
    .await
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn archive_load_requires_the_restore_pause() {
    let database = Database::new().await;
    let db = &database.admin;
    let restore = seed::pool_as(db, "cp_restore").await;

    // No pause at all keeps its original refusal.
    let none = archive(&restore).await.expect_err("no pause");
    assert_eq!(sqlstate(&none).as_deref(), Some("P0001"));
    // Another job's pause does not serialize with step 9.
    pause(db, "reports").await;
    let other = archive(&restore).await.expect_err("reports pause only");
    assert_eq!(sqlstate(&other).as_deref(), Some("55000"));
    assert!(
        other.to_string().contains("archive outside restore pause"),
        "{other}"
    );
    // With the restore's row the helper goes on as before, to its next
    // check: this bare fixture has no ledger cursor yet.
    pause(db, "all").await;
    let next = archive(&restore).await.expect_err("no ledger cursor");
    assert_eq!(sqlstate(&next).as_deref(), Some("P0002"));
    assert!(next.to_string().contains("ledger_cursor missing"), "{next}");
}

async fn user(db: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,'Gate') RETURNING id",
    )
    .bind(format!("gate-{}@example.test", Uuid::new_v4().simple()))
    .fetch_one(db)
    .await
    .expect("user")
}

/// A user who alone owns an active organization.
async fn sole_owner(db: &PgPool) -> (Uuid, Uuid) {
    let owner = user(db).await;
    let mut tx = db.begin().await.expect("seed tx");
    let organization: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Gate',$1,true) RETURNING id",
    )
    .bind(owner)
    .fetch_one(&mut *tx)
    .await
    .expect("organization");
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(organization)
    .bind(owner)
    .execute(&mut *tx)
    .await
    .expect("owner");
    tx.commit().await.expect("seed commit");
    (owner, organization)
}

/// The registry holds the deletion of `user`'s account.
async fn registered(db: &PgPool, registry_seq: i64, user: Uuid) {
    sqlx::query(
        "INSERT INTO public.deletion_registry (registry_seq,id,kind,user_id) VALUES ($1,gen_random_uuid(),'user',$2)",
    )
    .bind(registry_seq)
    .bind(user)
    .execute(db)
    .await
    .expect("registry entry");
}

async fn set_pauses(db: &PgPool, jobs: &[&str]) {
    sqlx::query("DELETE FROM public.maintenance_pause")
        .execute(db)
        .await
        .expect("clear pauses");
    for job in jobs {
        pause(db, job).await;
    }
}

async fn owners(db: &PgPool, organization: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.membership WHERE organization_id=$1 AND role='owner'",
    )
    .bind(organization)
    .fetch_one(db)
    .await
    .expect("owners")
}

async fn alerts(db: &PgPool, organization: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.operator_event WHERE target_id=$1 AND action='restore.run' AND details->>'alert'='restore_owner_missing'",
    )
    .bind(organization)
    .fetch_one(db)
    .await
    .expect("alerts")
}

async fn reapply(pool: &PgPool, user: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT public.account_delete_reapply($1)")
        .bind(user)
        .execute(pool)
        .await
        .map(|_| ())
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn ownerless_exception_holds_only_while_the_runner_stands() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = seed::pool_as(db, "cp_failover").await;

    // No pause, or only an unrelated job's: the last owner may not go.
    let (refused_user, refused_org) = sole_owner(db).await;
    registered(db, 1, refused_user).await;
    for jobs in [&[][..], &["reports"][..]] {
        set_pauses(db, jobs).await;
        let refused = reapply(&failover, refused_user)
            .await
            .expect_err("no runner pause");
        assert_eq!(sqlstate(&refused).as_deref(), Some("23514"), "{jobs:?}");
        assert_eq!(owners(db, refused_org).await, 1, "{jobs:?}");
    }
    assert_eq!(alerts(db, refused_org).await, 0);

    // The runner's own pause (a late --confirm) or the restore's `all`.
    for (seq, jobs) in [(2, ["deletion_runner"]), (3, ["all"])] {
        let (owner, organization) = sole_owner(db).await;
        registered(db, seq, owner).await;
        set_pauses(db, &jobs).await;
        reapply(&failover, owner).await.expect("runner paused");
        assert_eq!(owners(db, organization).await, 0, "{jobs:?}");
        assert_eq!(alerts(db, organization).await, 1, "{jobs:?}");
    }
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn registry_restore_of_a_sole_owner_under_the_runner_pause() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = seed::pool_as(db, "cp_failover").await;
    let (owner, organization) = sole_owner(db).await;
    // Step 16 released `all` and kept the runner: a late --confirm.
    set_pauses(db, &["deletion_runner"]).await;
    let entry = serde_json::json!({
        "registry_seq": 7,
        "id": Uuid::new_v4(),
        "kind": "user",
        "user_id": owner,
        "fenced_at": Utc::now(),
    });
    sqlx::query("SELECT public.deletion_registry_restore($1,$2)")
        .bind(entry)
        .bind(8_i64)
        .execute(&failover)
        .await
        .expect("confirm a deleted sole owner");
    assert_eq!(owners(db, organization).await, 0);
    assert_eq!(alerts(db, organization).await, 1);
    let anonymised: bool = sqlx::query_scalar(
        "SELECT state='deleted' AND email IS NULL AND name IS NULL FROM public.user WHERE id=$1",
    )
    .bind(owner)
    .fetch_one(db)
    .await
    .expect("user");
    assert!(anonymised);
}
