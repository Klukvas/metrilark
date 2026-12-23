//! R-16: a restored copy that only holds entries still keeps their numbers
//! away from a new fence, so the later `--confirm` applies them instead of
//! failing on a taken number (23505). Live migrated control plane, the copy
//! in memory, as `crates/cli/tests/reconcile_live`.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;
// Shared with the cli reconcile test; this file uses part of it.
#[allow(dead_code)]
#[path = "../../cli/tests/reconcile_live/seed.rs"]
mod seed;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{Duration, Utc};
use fixture::Database;
use metrilark_ops::restore::cp_failover::Failover;
use metrilark_ops::restore::cp_failover::reconcile::{
    MAX_COPY_SEQ, Mode, ReconcileOptions, VoidKey, void_key, void_message,
};
use metrilark_storage::lifecycle_copy::{
    CopyError, CopyHistory, FirstObject, HistoryFuture, HistoryPrefix, RegistryEntry,
};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use seed::Project;
use sqlx::PgPool;
use uuid::Uuid;

const HELD_SEQ: i64 = 41;

#[derive(Debug, Default)]
struct Copy(Vec<FirstObject>);

impl CopyHistory for Copy {
    fn read_first(&self, prefix: HistoryPrefix) -> HistoryFuture<'_> {
        let objects = self
            .0
            .iter()
            .filter(|object| prefix.holds(&object.key))
            .cloned()
            .collect();
        Box::pin(async move { Ok::<_, CopyError>(objects) })
    }
}

/// A property key deletion: never applied without `--confirm`.
fn hold_only_copy(project: &Project) -> Copy {
    let entry = key_entry(project, HELD_SEQ);
    Copy(vec![FirstObject {
        key: entry.key(),
        last_modified: Utc::now() - Duration::days(1),
        body: entry.body(),
    }])
}

fn key_entry(project: &Project, registry_seq: i64) -> RegistryEntry {
    RegistryEntry {
        registry_seq,
        id: Uuid::new_v4(),
        kind: "property_key".to_owned(),
        organization_id: Some(project.organization),
        project_id: Some(project.id),
        user_id: None,
        up_to_generation: None,
        key_name: Some("plan".to_owned()),
        fenced_at: Utc::now(),
    }
}

/// An entry and the signed void of it, checked with the returned key.
fn void_only_copy(project: &Project, registry_seq: i64) -> (Copy, VoidKey) {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).expect("pkcs8");
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("key pair");
    let public: [u8; 32] = pair.public_key().as_ref().try_into().expect("ed25519");
    let entry = key_entry(project, registry_seq);
    let signature = pair.sign(void_message(registry_seq, entry.id).as_bytes());
    let void = serde_json::json!({
        "registry_seq": registry_seq,
        "id": entry.id,
        "signature": STANDARD.encode(signature.as_ref()),
    });
    let stored = Utc::now() - Duration::days(1);
    let objects = vec![
        FirstObject {
            key: entry.key(),
            last_modified: stored,
            body: entry.body(),
        },
        FirstObject {
            key: void_key(registry_seq),
            last_modified: stored,
            body: void.to_string().into_bytes(),
        },
    ];
    (Copy(objects), VoidKey::new(public))
}

fn options(confirm: bool) -> ReconcileOptions {
    ReconcileOptions {
        mode: Mode::Pitr,
        confirm,
        deferred: false,
        journal_registry_seq: 0,
    }
}

/// What the fence does: the next registry number under the registry lock.
async fn new_fence(db: &PgPool, project: &Project) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO public.deletion_registry (registry_seq,id,kind,organization_id,project_id,fenced_at) \
         VALUES (nextval('public.deletion_registry_seq'),$1,'project',$2,$3,now()) RETURNING registry_seq",
    )
    .bind(Uuid::new_v4())
    .bind(project.organization)
    .bind(project.id)
    .fetch_one(db)
    .await
    .expect("new fence")
}

async fn floor_as(pool: &PgPool, value: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT public.deletion_registry_seq_floor($1)")
        .bind(value)
        .fetch_one(pool)
        .await
}

fn sqlstate(error: &sqlx::Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .map(|code| code.into_owned())
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn hold_only_copy_keeps_its_numbers_from_a_new_fence() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover_pool = seed::pool_as(db, "cp_failover").await;
    let failover = Failover::new(failover_pool.clone());
    let project = seed::project(db).await;
    seed::pause(db).await;
    let copy = hold_only_copy(&project);

    let held = failover
        .reconcile(&copy, &VoidKey::compiled(), options(false))
        .await
        .expect("hold-only reconcile");
    assert_eq!((held.restored, held.held.len()), (0, 1));
    assert!(seed::sequence(db, "deletion_registry_seq").await >= HELD_SEQ);

    let fenced = new_fence(db, &project).await;
    assert!(fenced > HELD_SEQ, "a new fence took {fenced}");

    let confirmed = failover
        .reconcile(&copy, &VoidKey::compiled(), options(true))
        .await
        .expect("--confirm after a new fence");
    assert_eq!(confirmed.restored, 1);
    assert!(confirmed.conflicts.is_empty(), "{:?}", confirmed.conflicts);
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn journal_cursor_above_holds_is_not_handed_to_a_new_fence() {
    const JOURNAL_SEQ: i64 = 90;
    let database = Database::new().await;
    let db = &database.admin;
    let failover = Failover::new(seed::pool_as(db, "cp_failover").await);
    let project = seed::project(db).await;
    seed::pause(db).await;
    let copy = hold_only_copy(&project);

    let summary = failover
        .reconcile(
            &copy,
            &VoidKey::compiled(),
            ReconcileOptions {
                journal_registry_seq: JOURNAL_SEQ,
                ..options(false)
            },
        )
        .await
        .expect("hold-only reconcile under a journal cursor");
    assert_eq!(
        (summary.restored, summary.lower_bound),
        (0, JOURNAL_SEQ + 1)
    );
    let fenced = new_fence(db, &project).await;
    assert_eq!(fenced, JOURNAL_SEQ + 1, "a new fence took {fenced}");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn voided_number_is_not_handed_to_a_new_fence() {
    const VOIDED_SEQ: i64 = 57;
    let database = Database::new().await;
    let db = &database.admin;
    let failover = Failover::new(seed::pool_as(db, "cp_failover").await);
    let project = seed::project(db).await;
    seed::pause(db).await;
    let (copy, key) = void_only_copy(&project, VOIDED_SEQ);

    let summary = failover
        .reconcile(&copy, &key, options(true))
        .await
        .expect("void-only reconcile");
    assert_eq!((summary.restored, summary.held.len()), (0, 0));
    let fenced = new_fence(db, &project).await;
    assert!(fenced > VOIDED_SEQ, "a new fence took voided {fenced}");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn seq_floor_only_raises_and_only_for_cp_failover() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover_pool = seed::pool_as(db, "cp_failover").await;

    // A fresh sequence hands out 1 next: a floor of 1 must still move it.
    assert_eq!(floor_as(&failover_pool, 1).await.expect("floor 1"), 1);
    assert_eq!(floor_as(&failover_pool, 50).await.expect("raise"), 50);
    assert_eq!(floor_as(&failover_pool, 7).await.expect("no lowering"), 50);
    assert_eq!(seed::sequence(db, "deletion_registry_seq").await, 50);
    let invalid = floor_as(&failover_pool, 0).await.expect_err("zero floor");
    assert_eq!(sqlstate(&invalid).as_deref(), Some("22023"));
    // The copy bound itself is allowed; above it a forged number is refused.
    for forged in [MAX_COPY_SEQ + 1, i64::MAX] {
        let refused = floor_as(&failover_pool, forged)
            .await
            .expect_err("above bound");
        assert_eq!(sqlstate(&refused).as_deref(), Some("22023"), "{forged}");
    }
    assert_eq!(seed::sequence(db, "deletion_registry_seq").await, 50);

    // The superuser passes EXECUTE but not the session_user guard.
    let superuser = floor_as(db, 60).await.expect_err("superuser refused");
    assert_eq!(sqlstate(&superuser).as_deref(), Some("42501"));
    for role in ["cp_api", "cp_deletion_runner", "cp_restore"] {
        let pool = seed::pool_as(db, role).await;
        let refused = floor_as(&pool, 60).await.expect_err(role);
        assert_eq!(sqlstate(&refused).as_deref(), Some("42501"), "{role}");
    }
    assert_eq!(seed::sequence(db, "deletion_registry_seq").await, 50);
    assert_eq!(
        floor_as(&failover_pool, MAX_COPY_SEQ).await.expect("bound"),
        MAX_COPY_SEQ
    );
}
