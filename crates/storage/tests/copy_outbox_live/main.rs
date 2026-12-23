//! 4-06 S13: the runner drains `registry_copy_outbox` into the CI Garage
//! (`scripts/ci.sh --only integration`, which exports METRILARK_DEV_S3_* and
//! METRILARK__CONTROL_DB__*): objects appear, a row goes only after its object
//! is confirmed, a repeat writes nothing and other bytes under a key stop it.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../billing_schema_live/fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "../billing_schema_live/lifecycle.rs"]
mod lifecycle;
#[allow(dead_code)]
#[path = "../lifecycle_fence_live/seed.rs"]
mod seed;
mod support;

use fixture::Database;
use metrilark_storage::deletion_runner::copy_outbox::{Drained, OutboxError, drain};
use metrilark_storage::lifecycle_copy::{CopyError, CopyPrefix, CopyStore};
use support::{PROJECT_NAME, expected_keys, garage, outbox, runner_pool, seed};

const LIMIT: usize = 1000;

#[tokio::test]
#[ignore = "needs compose PostgreSQL and the CI Garage; scripts/ci.sh --only integration"]
async fn registry_copy_outbox_writes_registry_and_lifecycle_objects() {
    let database = Database::new().await;
    let db = &database.admin;
    seed(db).await;
    let keys = expected_keys(db).await;
    let queued = usize::try_from(outbox(db).await).expect("count");
    assert_eq!(
        queued,
        keys.len(),
        "every copy row has one object: {keys:?}"
    );
    assert!(
        keys.iter()
            .any(|key| key.starts_with("registry/") && key.contains("-property_key-"))
    );
    assert!(
        keys.iter()
            .any(|key| key.starts_with("registry/") && key.contains("-project-"))
    );
    assert!(
        keys.iter()
            .any(|key| key.starts_with("registry/") && key.contains("-user-"))
    );
    assert!(
        keys.iter()
            .any(|key| key.ends_with("-00000000-0000-0000-0000-000000000000-deleted.json"))
    );

    let store = garage();
    let runner = runner_pool(db).await;
    let drained = drain(&runner, &store, LIMIT).await.expect("drain");
    assert_eq!(
        drained,
        Drained {
            written: queued,
            repeated: 0
        }
    );
    assert_eq!(outbox(db).await, 0, "rows go after their objects");
    for prefix in [CopyPrefix::Registry, CopyPrefix::Lifecycle] {
        let listed = store.list(prefix).await.expect("list");
        for key in keys.iter().filter(|key| key.starts_with(prefix.as_str())) {
            assert!(listed.contains(key), "{key} is listed");
        }
    }

    // A crash between the PUT and the DELETE leaves the row: the repeat compares
    // the bytes and writes nothing.
    let puts = store.puts();
    sqlx::query("INSERT INTO public.registry_copy_outbox (registry_seq) SELECT min(registry_seq) FROM public.deletion_registry")
        .execute(db)
        .await
        .expect("requeue");
    let repeated = drain(&runner, &store, LIMIT).await.expect("repeat");
    assert_eq!(
        repeated,
        Drained {
            written: 0,
            repeated: 1
        }
    );
    assert_eq!(store.puts(), puts, "a repeat is not a second object");
    assert_eq!(outbox(db).await, 0);

    // Other bytes under the key: the copy disagrees, the row stays for an operator.
    let next = support::account_deleted_in_stage_one(db).await;
    let key: String = sqlx::query_scalar("SELECT format('registry/%s-user-%s.json',registry_seq,id) FROM public.deletion_registry WHERE user_id=$1")
        .bind(next)
        .fetch_one(db)
        .await
        .expect("key");
    store.put_new(&key, b"{}".to_vec()).await.expect("planted");
    let error = drain(&runner, &store, LIMIT).await.expect_err("conflict");
    assert!(
        matches!(error, OutboxError::Copy(CopyError::Conflict)),
        "{error:?}"
    );
    assert_eq!(error.code(), "lifecycle_copy_conflict");
    assert!(outbox(db).await >= 1, "the row stays");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL and the CI Garage; scripts/ci.sh --only integration"]
async fn copy_objects_have_no_personal_data() {
    let database = Database::new().await;
    let db = &database.admin;
    let seeded = seed(db).await;
    let keys = expected_keys(db).await;
    let store = garage();
    drain(&runner_pool(db).await, &store, LIMIT)
        .await
        .expect("drain");
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM public.user WHERE name IS NOT NULL UNION SELECT name FROM public.organization",
    )
    .fetch_all(db)
    .await
    .expect("names");
    assert!(!seeded.emails.is_empty() && !names.is_empty());
    for key in &keys {
        let body = store.get(key).await.expect("get").expect("object");
        let text = String::from_utf8(body.clone()).expect("utf-8");
        let forbidden = seeded.emails.iter().chain(&names).map(String::as_str);
        for value in forbidden.chain([PROJECT_NAME, "@"]) {
            assert!(!text.contains(value), "{key} carries {value:?}");
        }
        let fields: serde_json::Value = serde_json::from_slice(&body).expect("json");
        let mut fields: Vec<&str> = fields
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        let allowed: &[&str] = if key.starts_with("registry/") {
            &[
                "fenced_at",
                "id",
                "key_name",
                "kind",
                "organization_id",
                "project_id",
                "registry_seq",
                "up_to_generation",
                "user_id",
            ]
        } else {
            &["at", "deletion_job_id", "event", "lifecycle_seq", "target"]
        };
        assert_eq!(fields, allowed, "{key}");
    }
}
