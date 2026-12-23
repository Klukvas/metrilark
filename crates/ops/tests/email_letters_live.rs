//! 4-08 S15: `metrilark email unsuppress` and `email maintenance-notice`
//! against a live migrated control plane (`scripts/ci.sh --only
//! integration`) under the real `cp_operator_cli` login: the removal and its
//! `email.unsuppress` journal row commit together, and the maintenance
//! letter goes once to every owner and admin of an active organization, with
//! its `email.maintenance_notice` journal row in the same transaction (4-08
//! S15b).
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;

use chrono::Duration;
use fixture::Database;
use metrilark_identity::SecretString;
use metrilark_ops::email_unsuppress::{NamedAddress, Unsuppressed, address_key, unsuppress};
use metrilark_ops::maintenance_notice::{MaintenanceNoticeError, queue_maintenance_notice};
use serde_json::json;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;

const KEY: &str = "fixture-suppression-key-000000000000000";

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

/// `cp_operator_cli` logs in for real with the superuser's password.
async fn operator(db: &PgPool) -> PgPool {
    let password = variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD");
    fixture::set_login_password("cp_operator_cli").await;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .expect("database");
    let options = PgConnectOptions::new()
        .host(&variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()))
        .port(variable("PORT").map_or(5432, |port| port.parse().expect("port")))
        .username("cp_operator_cli")
        .password(&password)
        .database(&database);
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("cp_operator_cli pool")
}

async fn journal(db: &PgPool) -> Vec<(String, Option<Uuid>, serde_json::Value)> {
    sqlx::query_as(
        "SELECT target_type,target_id,details FROM public.operator_event \
         WHERE action='email.unsuppress' AND actor_kind='operator' ORDER BY at,id",
    )
    .fetch_all(db)
    .await
    .expect("journal")
}

async fn listed(db: &PgPool, mac: &[u8; 32]) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.email_suppression WHERE address_hmac=$1)",
    )
    .bind(mac.as_slice())
    .fetch_one(db)
    .await
    .expect("suppression lookup")
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn email_unsuppress_removes_the_entry_and_journals_every_call() {
    let database = Database::new().await;
    let db = &database.admin;
    let pool = operator(db).await;
    let key = SecretString::from(KEY);
    let bounced = address_key(
        &key,
        &NamedAddress::parse("Bounced@Example.test").expect("address"),
    )
    .expect("key");
    let complained = address_key(
        &key,
        &NamedAddress::parse("complained@example.test").expect("address"),
    )
    .expect("key");
    let other = address_key(
        &key,
        &NamedAddress::parse("other@example.test").expect("address"),
    )
    .expect("key");
    for (mac, reason) in [
        (&bounced, "hard_bounce"),
        (&complained, "complaint"),
        (&other, "hard_bounce"),
    ] {
        sqlx::query("INSERT INTO public.email_suppression (address_hmac,reason) VALUES ($1,$2)")
            .bind(mac.as_slice())
            .bind(reason)
            .execute(db)
            .await
            .expect("suppression entry");
    }

    // The CLI's own key form finds the worker's entry, whatever the case.
    let again = address_key(
        &key,
        &NamedAddress::parse("bounced@example.test").expect("address"),
    )
    .expect("key");
    assert_eq!(
        unsuppress(&pool, &again).await,
        Ok(Unsuppressed::HardBounce)
    );
    assert_eq!(
        unsuppress(&pool, &complained).await,
        Ok(Unsuppressed::Complaint)
    );
    assert_eq!(
        unsuppress(&pool, &bounced).await,
        Ok(Unsuppressed::NotListed)
    );
    assert!(!listed(db, &bounced).await);
    assert!(!listed(db, &complained).await);
    assert!(listed(db, &other).await, "only the named entry goes");
    let rows = journal(db).await;
    assert_eq!(
        rows,
        vec![
            (
                "email_suppression".to_owned(),
                None,
                json!({"removed": true, "reason": "hard_bounce"})
            ),
            (
                "email_suppression".to_owned(),
                None,
                json!({"removed": true, "reason": "complaint"})
            ),
            (
                "email_suppression".to_owned(),
                None,
                json!({"removed": false, "reason": null})
            ),
        ]
    );

    // A refused journal row takes the removal back with it.
    sqlx::raw_sql(
        "CREATE FUNCTION public.test_refuse_journal() RETURNS trigger LANGUAGE plpgsql AS \
         $$BEGIN RAISE EXCEPTION 'journal refused'; END$$; \
         CREATE TRIGGER test_refuse_journal BEFORE INSERT ON public.operator_event \
         FOR EACH ROW EXECUTE FUNCTION public.test_refuse_journal();",
    )
    .execute(db)
    .await
    .expect("journal trigger");
    assert!(unsuppress(&pool, &other).await.is_err());
    assert!(listed(db, &other).await, "rolled back with its journal row");
    assert_eq!(journal(db).await.len(), 3);
    pool.close().await;
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn maintenance_notice_reaches_each_active_manager_once_for_the_named_window() {
    let database = Database::new().await;
    let db = &database.admin;
    let pool = operator(db).await;
    let owner = person(db, "owner").await;
    let admin = person(db, "admin").await;
    let viewer = person(db, "viewer").await;
    let deleted = person(db, "deleted").await;
    let first = organization(db, owner).await;
    let second = organization(db, owner).await;
    let deleting = organization(db, viewer).await;
    for (org, user, role) in [
        (first, admin, "admin"),
        (first, viewer, "viewer"),
        (second, admin, "admin"),
        (second, deleted, "admin"),
    ] {
        sqlx::query(
            "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,$3)",
        )
        .bind(org)
        .bind(user)
        .bind(role)
        .execute(db)
        .await
        .expect("membership");
    }
    sqlx::query("UPDATE public.\"user\" SET state='deleted',email=NULL,email_canonical=NULL,deleted_at=now() WHERE id=$1")
        .bind(deleted)
        .execute(db)
        .await
        .expect("deleted user");
    sqlx::query("UPDATE public.organization SET lifecycle_state='deleting.scheduled',deletion_requested_at=now() WHERE id=$1")
        .bind(deleting)
        .execute(db)
        .await
        .expect("deleting organization");

    // Any other instant than the window a letter written now names is refused.
    let now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT now()")
        .fetch_one(db)
        .await
        .expect("now");
    let wrong = metrilark_storage::mail::maintenance_window_start(now) + Duration::days(1);
    let expected = match queue_maintenance_notice(&pool, wrong).await {
        Err(MaintenanceNoticeError::StartMismatch { expected }) => expected,
        other => panic!("a wrong start must be refused: {other:?}"),
    };
    assert_eq!(letters(db).await, Vec::<(Uuid, Option<Uuid>)>::new());
    assert!(expected - now >= Duration::hours(72));
    assert!(expected - now < Duration::hours(96));

    assert_eq!(
        notices(db).await,
        Vec::new(),
        "a refused start is not journaled"
    );
    let (queued, start) = queue_for(&pool, expected).await;
    let mut managers = vec![(owner, None), (admin, None)];
    managers.sort();
    assert_eq!(queued, 2);
    assert_eq!(
        letters(db).await,
        managers,
        "one letter per user, viewers and the deleted out"
    );
    assert_eq!(notices(db).await, vec![notice(start)]);

    // A repeat sends the letters again (accepted) and is journaled again, so
    // the operator sees it in operator_event.
    let (queued, again) = queue_for(&pool, start).await;
    assert_eq!(queued, 2);
    let twice: Vec<_> = managers.iter().flat_map(|m| [*m, *m]).collect();
    assert_eq!(letters(db).await, twice);
    assert_eq!(notices(db).await, vec![notice(start), notice(again)]);

    // A refused journal row takes the letters back with it.
    sqlx::raw_sql(
        "CREATE FUNCTION public.test_refuse_journal() RETURNS trigger LANGUAGE plpgsql AS \
         $$BEGIN RAISE EXCEPTION 'journal refused'; END$$; \
         CREATE TRIGGER test_refuse_journal BEFORE INSERT ON public.operator_event \
         FOR EACH ROW EXECUTE FUNCTION public.test_refuse_journal();",
    )
    .execute(db)
    .await
    .expect("journal trigger");
    let refused = match queue_maintenance_notice(&pool, again).await {
        Err(MaintenanceNoticeError::StartMismatch { expected }) => {
            queue_maintenance_notice(&pool, expected).await
        }
        other => other,
    };
    assert!(
        matches!(refused, Err(MaintenanceNoticeError::Db(_))),
        "{refused:?}"
    );
    assert_eq!(letters(db).await, twice, "rolled back with its journal row");
    assert_eq!(notices(db).await.len(), 2);
    pool.close().await;
}

/// Queues the letters for `start`, or once more for the next window when the
/// day turned at 01:00 UTC since `start` was computed. Returns the count and
/// the start the letters name.
async fn queue_for(
    pool: &PgPool,
    start: chrono::DateTime<chrono::Utc>,
) -> (u64, chrono::DateTime<chrono::Utc>) {
    match queue_maintenance_notice(pool, start).await {
        Ok(queued) => (queued, start),
        Err(MaintenanceNoticeError::StartMismatch { expected }) => (
            queue_maintenance_notice(pool, expected)
                .await
                .expect("maintenance letters"),
            expected,
        ),
        Err(error) => panic!("maintenance letters: {error:?}"),
    }
}

/// The journal row of one maintenance notice run.
fn notice(start: chrono::DateTime<chrono::Utc>) -> (String, Option<Uuid>, serde_json::Value) {
    (
        "notification_outbox".to_owned(),
        None,
        json!({ "start": start.to_rfc3339_opts(chrono::SecondsFormat::Secs, true) }),
    )
}

/// `(target_type, target_id, details)` of the maintenance notice runs.
async fn notices(db: &PgPool) -> Vec<(String, Option<Uuid>, serde_json::Value)> {
    sqlx::query_as(
        "SELECT target_type,target_id,details FROM public.operator_event \
         WHERE action='email.maintenance_notice' AND actor_kind='operator' ORDER BY at,id",
    )
    .fetch_all(db)
    .await
    .expect("journal")
}

/// `(user_id, organization_id)` of the maintenance letters, by user.
async fn letters(db: &PgPool) -> Vec<(Uuid, Option<Uuid>)> {
    sqlx::query_as(
        "SELECT user_id,organization_id FROM public.notification_outbox \
         WHERE kind='maintenance.planned' AND state='pending' ORDER BY user_id",
    )
    .fetch_all(db)
    .await
    .expect("letters")
}

async fn person(db: &PgPool, label: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,$2) RETURNING id",
    )
    .bind(format!("{label}-{}@example.test", Uuid::new_v4().simple()))
    .bind(label)
    .fetch_one(db)
    .await
    .expect("user")
}

/// The owner check is deferred: organization and owner commit together.
async fn organization(db: &PgPool, owner: Uuid) -> Uuid {
    let mut tx = db.begin().await.expect("seed tx");
    let organization: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Letters',$1,false) RETURNING id",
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
    organization
}
