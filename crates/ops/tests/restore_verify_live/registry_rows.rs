//! Check 4: no rows of a registry entry left in ClickHouse (`maint`), the
//! journal (`journal_maint`, under the cleanup key) and the exports bucket.
use super::fixture::{Seeded, clean_slate, env, login, seed_raw};
use metrilark_ops::restore::verify::{Outcome, RowSources, run_registry_rows};
use metrilark_processing::deletion::ch::MaintClient;
use metrilark_processing::deletion::verify::journal::JournalMaint;
use metrilark_processing::registry::RegistrySnapshot;
use metrilark_storage::export_store::{
    ExportBody, ExportObjectKey, ExportObjects, ExportPrefix, ExportStoreError, StoreFuture,
    StoredObject,
};
use serde_json::Value;
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgConnection, Row};
use std::ops::Range;
use std::sync::Mutex;
use uuid::Uuid;

/// The bucket as an in-memory list: this run has no Garage.
#[derive(Debug, Default)]
struct Bucket(Mutex<Vec<String>>);

impl Bucket {
    fn insert(&self, key: &ExportObjectKey) {
        self.0.lock().expect("keys").push(key.as_str().to_owned());
    }
}

impl ExportObjects for Bucket {
    fn put<'a>(&'a self, key: &'a ExportObjectKey, _body: ExportBody) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            self.insert(key);
            Ok(())
        })
    }
    fn get_range<'a>(
        &'a self,
        _key: &'a ExportObjectKey,
        _range: Range<u64>,
    ) -> StoreFuture<'a, Vec<u8>> {
        Box::pin(async { Err(ExportStoreError::NotFound) })
    }
    fn list<'a>(&'a self, prefix: &'a ExportPrefix) -> StoreFuture<'a, Vec<StoredObject>> {
        Box::pin(async move {
            let keys = self.0.lock().expect("keys");
            Ok(keys
                .iter()
                .filter(|key| prefix.contains(key))
                .map(|key| StoredObject {
                    key: key.clone(),
                    size: 1,
                })
                .collect())
        })
    }
    fn delete<'a>(&'a self, _key: &'a ExportObjectKey) -> StoreFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn delete_prefix<'a>(&'a self, _prefix: &'a ExportPrefix) -> StoreFuture<'a, usize> {
        Box::pin(async { Ok(0) })
    }
}

/// Registry entries of one organization and one project of it.
fn registry(seeded: &Seeded) -> RegistrySnapshot {
    let mut registry = RegistrySnapshot::default();
    registry.organizations.insert(seeded.organization);
    registry.projects.insert(seeded.project, 1);
    registry
        .project_organizations
        .insert(seeded.project, seeded.organization);
    registry
}

async fn run(seeded: &Seeded, bucket: &Bucket) -> Outcome {
    let journal = PgPoolOptions::new()
        .max_connections(1)
        .connect(&env("METRILARK_S23B_JOURNAL_MAINT_URL"))
        .await
        .expect("journal_maint login");
    let rows = JournalMaint::new(journal.clone());
    let sources = RowSources {
        maint: &MaintClient::new(login("maint")),
        journal: &rows,
        exports: bucket,
        environments: &[(seeded.project, seeded.environment)],
        organization_projects: &[(seeded.project, seeded.organization)],
    };
    let outcome = run_registry_rows(&sources, &registry(seeded)).await;
    journal.close().await;
    outcome
}

/// `(entry kind, store)` of each count that is not zero.
fn remaining(outcome: &Outcome) -> Vec<(String, String)> {
    let Outcome::Failed { code, details } = outcome else {
        panic!("expected a failure, got {outcome:?}");
    };
    assert_eq!(*code, "registry_rows_remain");
    details["remaining"]
        .as_array()
        .expect("remaining")
        .iter()
        .map(|entry: &Value| {
            (
                entry["entry"]["kind"].as_str().expect("kind").to_owned(),
                entry["store"].as_str().expect("store").to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
#[ignore = "needs the throwaway ClickHouse and journal of this file's header"]
async fn restore_verify_registry_rows_pass_when_every_store_is_empty() {
    clean_slate().await;
    let gone = Seeded {
        organization: Uuid::new_v4(),
        project: Uuid::new_v4(),
        environment: Uuid::new_v4(),
    };
    match run(&gone, &Bucket::default()).await {
        // Organization and project entries, each in the three stores.
        Outcome::Passed(details) => assert_eq!(details["counted"], 6),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
#[ignore = "needs the throwaway ClickHouse and journal of this file's header"]
async fn restore_verify_registry_rows_fail_on_rows_that_came_back_with_the_copy() {
    clean_slate().await;
    let seeded = seed_raw().await;
    let found = remaining(&run(&seeded, &Bucket::default()).await);
    assert!(found.contains(&("organization".into(), "clickhouse".into())));
    assert!(found.contains(&("project".into(), "clickhouse".into())));
    assert!(found.iter().all(|(_, store)| store == "clickhouse"));

    clean_slate().await;
    let bucket = Bucket::default();
    bucket.insert(&ExportObjectKey::new(
        seeded.organization,
        seeded.project,
        Uuid::new_v4(),
    ));
    let found = remaining(&run(&seeded, &bucket).await);
    assert!(found.contains(&("organization".into(), "exports".into())));
    assert!(found.contains(&("project".into(), "exports".into())));
}

#[tokio::test]
#[ignore = "needs the throwaway ClickHouse and journal of this file's header"]
async fn restore_verify_registry_rows_are_unavailable_while_the_cleanup_key_is_held() {
    clean_slate().await;
    let gone = Seeded {
        organization: Uuid::new_v4(),
        project: Uuid::new_v4(),
        environment: Uuid::new_v4(),
    };
    // The purge's own session holds the cleanup key (10601, 4).
    let mut purge = PgConnection::connect(&env("METRILARK_S23B_JOURNAL_MAINT_URL"))
        .await
        .expect("purge session");
    let held: bool = sqlx::query("SELECT journal.cleanup_leader_try()")
        .fetch_one(&mut purge)
        .await
        .expect("lock")
        .get(0);
    assert!(held);
    let outcome = run(&gone, &Bucket::default()).await;
    purge.close().await.expect("purge gone");
    assert_eq!(
        outcome,
        Outcome::Unavailable {
            code: "registry_rows_journal_busy"
        }
    );
}
