//! 4-06 S15: the CLI's half of `lifecycle cancel` through `PgOperator` —
//! the `cancelled` object in the copy before COMMIT, a rolled-back cancel
//! when the PUT fails, and a repeat that writes nothing.
use super::fixture::Database;
use super::lifecycle::{Subscription, organization, request, subscribe};
use super::seed::state;
use super::{audit_rows, operator_events};
use metrilark_core::config::PostgresSettings;
use metrilark_storage::lifecycle_copy::{CopyError, LifecycleCopy, PutFuture};
use metrilark_storage::operator::{CancelOutcome, LifecycleOperatorError, PgOperator};
use sqlx::PgPool;
use std::sync::Mutex;

/// The copy in memory; `refuse` makes every PUT fail.
#[derive(Debug, Default)]
struct Copy {
    refuse: bool,
    objects: Mutex<Vec<(String, serde_json::Value)>>,
}

impl LifecycleCopy for Copy {
    fn put<'a>(&'a self, key: &'a str, body: Vec<u8>) -> PutFuture<'a> {
        Box::pin(async move {
            if self.refuse {
                return Err(CopyError::Rejected);
            }
            let body = serde_json::from_slice(&body).expect("copy body is JSON");
            self.objects
                .lock()
                .expect("copy")
                .push((key.to_owned(), body));
            Ok(())
        })
    }
}

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

/// `PgOperator` as the CLI builds it: the `cp_operator_cli` login itself.
/// The fixture's roles are its own (it refuses a cluster with CP roles), so
/// the login gets the superuser's password for the test.
async fn operator(db: &PgPool) -> PgOperator {
    let password = variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD");
    crate::fixture::set_login_password("cp_operator_cli").await;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .expect("database");
    let settings = PostgresSettings {
        host: variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()),
        port: variable("PORT").map_or(5432, |port| port.parse().expect("port")),
        user: "cp_operator_cli".into(),
        database,
        max_connections: 2,
        acquire_timeout_ms: 5000,
        password: Some(password.into()),
        password_file: None,
    };
    PgOperator::new(&settings).expect("operator")
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn operator_cancel_writes_copy_event_and_audit_once() {
    let database = Database::new().await;
    let db = &database.admin;
    let operator = operator(db).await;
    let org = organization(db).await;
    subscribe(db, org, Subscription::Active).await;
    let job = request(db, org).await;

    // A failed PUT rolls the cancel back: nothing journaled, still scheduled.
    let down = Copy {
        refuse: true,
        ..Copy::default()
    };
    assert!(matches!(
        operator
            .cancel_deletion(job, "owner asked by mail", &down)
            .await,
        Err(LifecycleOperatorError::CopyUnavailable)
    ));
    assert_eq!(state(db, job).await, "deleting.scheduled");
    assert!(operator_events(db, job, "reason").await.is_empty());

    let copy = Copy::default();
    let outcome = operator
        .cancel_deletion(job, "owner asked by mail", &copy)
        .await
        .expect("cancel");
    let CancelOutcome::Cancelled { lifecycle_seq } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(state(db, job).await, "cancelled");
    let (target_kind, target_id, at): (String, uuid::Uuid, chrono::DateTime<chrono::Utc>) =
        sqlx::query_as(
            "SELECT target_kind,target_id,at FROM public.lifecycle_event WHERE lifecycle_seq=$1",
        )
        .bind(lifecycle_seq)
        .fetch_one(db)
        .await
        .expect("cancelled event");
    let objects = copy.objects.lock().expect("copy").clone();
    assert_eq!(objects.len(), 1, "{objects:?}");
    let (key, body) = &objects[0];
    assert_eq!(
        key,
        &format!("lifecycle/{lifecycle_seq}-{job}-cancelled.json")
    );
    assert_eq!(body["lifecycle_seq"], lifecycle_seq);
    assert_eq!(body["event"], "cancelled");
    assert_eq!(body["target"]["kind"], target_kind.as_str());
    assert_eq!(body["target"]["id"], target_id.to_string());
    let copied_at: chrono::DateTime<chrono::Utc> =
        body["at"].as_str().expect("at").parse().expect("timestamp");
    assert_eq!(copied_at, at, "the copy carries the event's own time");
    let audit = audit_rows(db, job).await;
    assert_eq!(operator_events(db, job, "reason").await.len(), 1);

    // The repeat answers the same number and writes nothing anywhere.
    let again = operator
        .cancel_deletion(job, "owner asked by mail", &copy)
        .await
        .expect("repeat");
    assert_eq!(again, CancelOutcome::AlreadyCancelled { lifecycle_seq });
    assert_eq!(copy.objects.lock().expect("copy").len(), 1);
    assert_eq!(operator_events(db, job, "reason").await.len(), 1);
    assert_eq!(audit_rows(db, job).await, audit);
}
