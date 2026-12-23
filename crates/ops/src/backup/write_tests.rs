//! Manifests against in-memory buckets.
use super::*;
use crate::backup::manifest::usable_backups;
use crate::restore::cp_restore::RegistryMaximums;
use crate::restore::journal::cursors::{
    JournalCursorSnapshot, JournalMetaSnapshot, JournalPosition, JournalSnapshot,
};
use metrilark_storage::backup_store::BucketFuture;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Default)]
struct Memory(Mutex<BTreeMap<String, Vec<u8>>>);

#[path = "ledger_tests.rs"]
mod ledger;

impl Memory {
    fn with(objects: &[(&str, &[u8])]) -> Self {
        let memory = Self::default();
        for (key, body) in objects {
            memory
                .0
                .lock()
                .expect("bucket")
                .insert((*key).to_owned(), body.to_vec());
        }
        memory
    }
    fn keys(&self) -> Vec<String> {
        self.0.lock().expect("bucket").keys().cloned().collect()
    }
}

impl ManifestSink for Memory {
    fn get<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>> {
        let found = self.0.lock().expect("bucket").get(key).cloned();
        Box::pin(async move { Ok(found) })
    }
    fn put_new<'a>(&'a self, key: &'a str, body: Vec<u8>) -> BucketFuture<'a, ()> {
        let mut objects = self.0.lock().expect("bucket");
        let result = if objects.contains_key(key) {
            Err(BucketError::Precondition)
        } else {
            objects.insert(key.to_owned(), body);
            Ok(())
        };
        Box::pin(async move { result })
    }
    fn list<'a>(&'a self, prefix: &'a str) -> BucketFuture<'a, Vec<String>> {
        let keys = self
            .keys()
            .into_iter()
            .filter(|key| key.starts_with(prefix))
            .collect();
        Box::pin(async move { Ok(keys) })
    }
}

impl BackupSource for Memory {
    fn digests<'a>(&'a self, prefix: &'a str) -> BucketFuture<'a, Vec<ObjectDigest>> {
        let digests = self
            .0
            .lock()
            .expect("bucket")
            .iter()
            .filter(|(key, _)| key.starts_with(prefix))
            .map(|(key, body)| ObjectDigest {
                key: key.clone(),
                version_id: None,
                size: body.len() as u64,
                sha256: Sha256::digest(body).into(),
            })
            .collect();
        Box::pin(async move { Ok(digests) })
    }
}

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("time")
        .with_timezone(&Utc)
}

fn start(id: &str) -> StartManifest {
    StartManifest {
        backup_id: id.to_owned(),
        store: Store::Pg,
        tool: "pgbackrest".to_owned(),
        tool_version: "2.60.0".to_owned(),
        app_git_sha: "0123abcd".to_owned(),
        started_at: at("2026-12-16T04:30:00Z"),
    }
}

fn cursors() -> Cursors {
    let id = Uuid::from_u128(1);
    Cursors {
        journal: JournalSnapshot {
            meta: JournalMetaSnapshot {
                dataset_id: id,
                activation_id: id,
                epoch: 1,
                generation: 1,
            },
            cursor: JournalCursorSnapshot {
                dataset_id: id,
                activation_id: id,
                epoch: 1,
                position: Some(JournalPosition { txid: 900, seq: 41 }),
                registry_seq: 7,
                certificate_kind: "processed".to_owned(),
                processed_until: None,
            },
            oldest: Some(JournalPosition { txid: 800, seq: 1 }),
            ledger_position: None,
        },
        ledger_cursor: None,
        registry: RegistryMaximums {
            registry_seq: Some(12),
            lifecycle_seq: None,
        },
    }
}

fn pg_done(id: &str) -> DoneRequest {
    DoneRequest {
        store: Store::Pg,
        backup_id: id.to_owned(),
        objects_prefix: format!("pg/backup/metrilark/{id}/"),
        details: json!({"label": id, "start_lsn": "0/3000028", "stop_lsn": "0/3000100",
                        "timeline": 1, "migration_version": 202612160003_u64}),
        now: at("2026-12-16T04:41:00Z"),
    }
}

#[tokio::test]
async fn backup_manifest_start_done_fields_and_sha256() {
    let evidence = Memory::default();
    let id = "20261216-043000f";
    let source = Memory::with(&[
        (
            "pg/backup/metrilark/20261216-043000f/backup.manifest",
            b"ciphertext-1",
        ),
        (
            "pg/backup/metrilark/20261216-043000f/pg_data/PG_VERSION.zst",
            b"ciphertext-22",
        ),
        (
            "pg/backup/metrilark/20261215-043000f/backup.manifest",
            b"older copy",
        ),
    ]);
    write_start(&evidence, &start(id)).await.expect("start");
    // A retried start with the same bytes is the same manifest.
    write_start(&evidence, &start(id))
        .await
        .expect("start repeat");

    let done = write_done(&evidence, &source, cursors(), &pg_done(id))
        .await
        .expect("done");
    let stored: Value =
        serde_json::from_slice(&evidence.0.lock().expect("bucket")[&done_key(Store::Pg, id)])
            .expect("json");
    for field in [
        "backup_id",
        "store",
        "tool",
        "tool_version",
        "app_git_sha",
        "started_at",
        "finished_at",
        "expires_at",
    ] {
        assert!(stored.get(field).is_some(), "{field}");
    }
    assert_eq!(stored["expires_at"], json!("2027-01-07T04:41:00Z"));
    assert_eq!(stored["salt_excluded"], json!(true));
    assert_eq!(stored["details"]["stop_lsn"], json!("0/3000100"));
    assert_eq!(
        stored["cursors"]["journal"]["cursor"]["registry_seq"],
        json!(7)
    );
    assert_eq!(
        stored["cursors"]["journal"]["oldest"],
        json!({"txid": 800, "seq": 1})
    );
    assert_eq!(
        stored["cursors"]["registry"],
        json!({"registry_seq": 12, "lifecycle_seq": null})
    );
    // Only this copy's objects, each with the sha256 of its stored bytes.
    assert_eq!(done.objects.len(), 2);
    let expected: String = Sha256::digest(b"ciphertext-22")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(stored["objects"][1]["sha256"], json!(expected));
    assert_eq!(stored["objects"][1]["size"], json!(13));

    // done is never replaced; a start with other bytes neither.
    let again = write_done(&evidence, &source, cursors(), &pg_done(id)).await;
    assert_eq!(again.err(), Some(ManifestWriteError::AlreadyWritten));
    let mut other = start(id);
    other.tool_version = "2.61.0".to_owned();
    assert_eq!(
        write_start(&evidence, &other).await.err(),
        Some(ManifestWriteError::AlreadyWritten)
    );
}

#[tokio::test]
async fn manifest_done_missing_means_backup_unusable() {
    let evidence = Memory::default();
    let source = Memory::with(&[("pg/backup/metrilark/a/backup.manifest", b"x")]);
    write_start(&evidence, &start("a")).await.expect("start a");
    write_start(&evidence, &start("b")).await.expect("start b");
    write_done(&evidence, &source, cursors(), &pg_done("a"))
        .await
        .expect("done a");
    // b started and never finished: restore must not see it.
    assert_eq!(
        usable_backups(Store::Pg, &evidence.keys()),
        vec!["a".to_owned()]
    );
    assert!(usable_backups(Store::Ch, &evidence.keys()).is_empty());

    // No start, no done; no objects, no done.
    let missing = write_done(&evidence, &source, cursors(), &pg_done("c")).await;
    assert_eq!(missing.err(), Some(ManifestWriteError::StartMissing));
    let empty = write_done(&evidence, &Memory::default(), cursors(), &pg_done("b")).await;
    assert_eq!(empty.err(), Some(ManifestWriteError::NoObjects));
    assert_eq!(
        usable_backups(Store::Pg, &evidence.keys()),
        vec!["a".to_owned()]
    );
}

#[test]
fn pg_details_need_exactly_the_copy_fields() {
    let good = pg_done("x").details;
    assert!(check_details(Store::Pg, &good));
    let mut extra = good.clone();
    extra["salt"] = json!("no");
    assert!(!check_details(Store::Pg, &extra));
    let mut bad_lsn = good.clone();
    bad_lsn["stop_lsn"] = json!("3000100");
    assert!(!check_details(Store::Pg, &bad_lsn));
    assert!(!check_details(
        Store::Ch,
        &json!({"freeze_at": "2026-12-16T03:30:00Z"})
    ));
    assert!(!check_details(Store::Ch, &json!([])));
    assert!(check_details(Store::Ledger, &json!({"day": "2026-12-15"})));
}

fn ch_details(checkpoint: Value) -> Value {
    json!({"freeze_at": "2026-12-16T03:30:00Z", "clickhouse_migration_version": 4,
           "schema_fingerprint": "ab".repeat(32), "ingest_checkpoint": checkpoint,
           "mapping_v": 1, "metrics_v": 1})
}

#[tokio::test]
async fn ch_manifest_has_ingest_checkpoint() {
    let evidence = Memory::default();
    let source = Memory::with(&[("ch/ch-20261216.tar.age", b"age-ciphertext")]);
    let mut start = start("ch-20261216");
    start.store = Store::Ch;
    start.tool = "clickhouse-backup".to_owned();
    write_start(&evidence, &start).await.expect("start");
    let checkpoint = json!({"dataset_id": Uuid::from_u128(1), "activation_id": Uuid::from_u128(2),
                            "journal_epoch": 1, "journal_txid": 900, "journal_seq": 41,
                            "processed_until": "2026-12-16 03:29:59.000000"});
    let request = |details: Value| DoneRequest {
        store: Store::Ch,
        backup_id: "ch-20261216".to_owned(),
        objects_prefix: "ch/ch-20261216.tar.age".to_owned(),
        details,
        now: at("2026-12-16T03:41:00Z"),
    };
    // Without the checkpoint field, or with another field, nothing is written.
    let mut without = ch_details(Value::Null);
    without
        .as_object_mut()
        .expect("object")
        .remove("ingest_checkpoint");
    let refused = write_done(&evidence, &source, cursors(), &request(without)).await;
    assert_eq!(refused.err(), Some(ManifestWriteError::Arguments));

    let done = write_done(
        &evidence,
        &source,
        cursors(),
        &request(ch_details(checkpoint)),
    )
    .await
    .expect("done");
    assert_eq!(done.expires_at, at("2026-12-24T03:41:00Z"));
    let stored: Value = serde_json::from_slice(
        &evidence.0.lock().expect("bucket")[&done_key(Store::Ch, "ch-20261216")],
    )
    .expect("json");
    assert_eq!(
        stored["details"]["ingest_checkpoint"]["journal_txid"],
        json!(900)
    );
    assert_eq!(stored["details"]["mapping_v"], json!(1));
    assert_eq!(stored["objects"][0]["key"], json!("ch/ch-20261216.tar.age"));
    // An empty ingest_checkpoint (a fresh stand) is recorded as null.
    assert!(check_details(Store::Ch, &ch_details(Value::Null)));
}

impl metrilark_storage::backup_store::ManifestHistory for Memory {
    fn first_version<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>> {
        let version = self
            .0
            .lock()
            .expect("bucket")
            .get(&format!("first/{key}"))
            .cloned();
        Box::pin(async move { Ok(version) })
    }
}

#[tokio::test]
async fn planning_does_not_select_a_replacement_or_an_unverifiable_manifest() {
    use crate::backup::plan::read_points;
    let id = "pg-plan";
    let key = done_key(Store::Pg, id);
    let first = format!("first/{key}");
    let evidence = Memory::default();
    let source = Memory::with(&[("pg/backup/metrilark/pg-plan/data", b"stored")]);
    write_start(&evidence, &start(id)).await.expect("start");
    write_done(&evidence, &source, cursors(), &pg_done(id))
        .await
        .expect("done");
    assert_eq!(
        read_points(&evidence, Store::Pg).await,
        Err("manifest_history_failed")
    );
    let body = evidence.get(&key).await.expect("read").expect("done");
    evidence.put_new(&first, body.clone()).await.expect("pin");
    let points = read_points(&evidence, Store::Pg).await.expect("intact");
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].backup_id, id);
    let mut changed: serde_json::Value = serde_json::from_slice(&body).expect("json");
    changed["finished_at"] = json!("2026-12-15T00:00:00Z");
    let bytes = changed.to_string().into_bytes();
    evidence
        .0
        .lock()
        .expect("bucket")
        .insert(key, bytes.clone());
    assert_eq!(
        read_points(&evidence, Store::Pg).await,
        Err("manifest_changed")
    );
    evidence.0.lock().expect("bucket").insert(first, bytes);
    assert_eq!(
        read_points(&evidence, Store::Pg).await,
        Err("manifest_invalid")
    );
}
