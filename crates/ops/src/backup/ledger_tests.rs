use super::*;
use crate::backup::{
    ledger::LedgerCopy,
    plan::{choose, read_points},
};
use crate::restore::cp_restore::LedgerCursorSnapshot;
use metrilark_storage::backup_store::ManifestHistory;

struct Evidence {
    current: Memory,
    original: Memory,
}

impl ManifestSink for Evidence {
    fn get<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>> {
        self.current.get(key)
    }
    fn put_new<'a>(&'a self, key: &'a str, body: Vec<u8>) -> BucketFuture<'a, ()> {
        self.current.put_new(key, body)
    }
    fn list<'a>(&'a self, prefix: &'a str) -> BucketFuture<'a, Vec<String>> {
        self.current.list(prefix)
    }
}

impl ManifestHistory for Evidence {
    fn first_version<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>> {
        self.original.get(key)
    }
}

struct Archive(Vec<ObjectDigest>);
impl BackupSource for Archive {
    fn digests<'a>(&'a self, prefix: &'a str) -> BucketFuture<'a, Vec<ObjectDigest>> {
        assert_eq!(prefix, "ledger/");
        Box::pin(async { Ok(self.0.clone()) })
    }
}

impl metrilark_storage::backup_store::VersionedSource for Archive {
    fn digest_version<'a>(
        &'a self,
        key: &'a str,
        version: Option<&'a str>,
    ) -> BucketFuture<'a, Option<ObjectDigest>> {
        assert_eq!(version, Some("v1"));
        let digest = self.0.iter().find(|row| row.key == key).cloned();
        Box::pin(async move { Ok(digest) })
    }
}

#[tokio::test]
async fn identical_latest_bytes_do_not_replace_any_recorded_version() {
    let (start, request, archive, cursor) = fixture();
    let evidence = Evidence {
        original: Memory::default(),
        current: Memory::default(),
    };
    for bucket in [&evidence.original, &evidence.current] {
        write_start(bucket, &start).await.expect("start");
        from_fixture(bucket, &archive, cursor.clone(), &request)
            .await
            .expect("done");
    }
    let points = read_points(&evidence, Store::Ledger).await.expect("points");
    let plan = choose(&points, request.now, request.now);
    let copy = LedgerCopy::read(&evidence, &plan, request.now)
        .await
        .expect("copy");
    copy.verify_versions(&archive)
        .await
        .expect("original versions");
    for index in 0..archive.0.len() {
        for fault in 0..5 {
            let mut other = Archive(archive.0.clone());
            match fault {
                0 => {
                    other.0.remove(index);
                }
                1 => other.0[index].sha256[0] ^= 1,
                2 => other.0[index].size += 1,
                3 => other.0[index].version_id = None,
                _ => other.0[index].version_id = Some("later".into()),
            }
            assert!(
                copy.verify_versions(&other).await.is_err(),
                "{index} {fault}"
            );
        }
    }
}

fn fixture() -> (StartManifest, DoneRequest, Archive, Cursors) {
    let mut start = start("range-1");
    start.store = Store::Ledger;
    let done = DoneRequest {
        backup_id: start.backup_id.clone(),
        store: Store::Ledger,
        objects_prefix: "ledger/".into(),
        details: json!({"archive_from":"2026-12-13","archive_through":"2026-12-15"}),
        now: at("2026-12-16T05:00:00Z"),
    };
    let mut cursor = cursors();
    let meta = &cursor.journal.meta;
    cursor.ledger_cursor = Some(LedgerCursorSnapshot {
        dataset_id: meta.dataset_id,
        activation_id: meta.activation_id,
        epoch: meta.epoch,
        txid: Some(888),
        seq: Some(41),
        sealed_until: Some(at("2026-12-15T23:00:00Z")),
    });
    let mut objects = vec![];
    for day in 13..=15 {
        for ext in ["json", "done.json"] {
            objects.push(ObjectDigest {
                key: format!("ledger/2026-12-{day}.{ext}"),
                size: 44,
                sha256: [day; 32],
                version_id: Some("v1".into()),
            });
        }
    }
    (start, done, Archive(objects), cursor)
}

#[tokio::test]
async fn first_and_current_of_each_manifest_are_required_and_plan_cannot_drift() {
    let (start, request, archive, cursor) = fixture();
    let evidence = Evidence {
        original: Memory::default(),
        current: Memory::default(),
    };
    for bucket in [&evidence.original, &evidence.current] {
        write_start(bucket, &start).await.expect("start");
        from_fixture(bucket, &archive, cursor.clone(), &request)
            .await
            .expect("done");
    }
    let points = read_points(&evidence, Store::Ledger).await.expect("points");
    let now = request.now;
    let mut plan = choose(&points, now, now);
    let copy = LedgerCopy::read(&evidence, &plan, now).await.expect("copy");
    assert_eq!(copy.days().len(), 3);
    assert_eq!(copy.pin().from.to_string(), "2026-12-13");
    assert_eq!(copy.pin().through.to_string(), "2026-12-15");
    assert!(
        LedgerCopy::read(&evidence, &plan, now + Store::Ledger.lifetime())
            .await
            .is_err()
    );
    for bucket in [&evidence.original, &evidence.current] {
        for key in bucket.keys() {
            let body = bucket.0.lock().expect("lock").remove(&key).expect("exists");
            assert!(LedgerCopy::read(&evidence, &plan, now).await.is_err());
            let mut changed = body.clone();
            changed.push(b' ');
            bucket.0.lock().expect("lock").insert(key.clone(), changed);
            assert!(LedgerCopy::read(&evidence, &plan, now).await.is_err());
            bucket.0.lock().expect("lock").insert(key, body);
        }
    }
    plan.ledger.as_mut().expect("ledger").started_at = now;
    assert!(LedgerCopy::read(&evidence, &plan, now).await.is_err());
}

#[tokio::test]
async fn writer_rejects_bad_edges_incomplete_pairs_and_a_foreign_cursor() {
    for mode in 0..15 {
        let (start, mut req, mut archive, mut cursors) = fixture();
        let ledger = cursors.ledger_cursor.as_mut().expect("cursor");
        match mode {
            0..=5 => {
                archive.0.remove(mode);
            }
            6 => archive.0[1] = archive.0[0].clone(),
            7 => archive.0[1].version_id = None,
            8 => archive.0[1].key = "ledger/2026-12-12.done.json".into(),
            9 => ledger.activation_id = Uuid::nil(),
            10 => ledger.sealed_until = Some(at("2026-12-15T22:00:00Z")),
            11 => req.details["archive_from"] = json!("2026-12-14"),
            12 => req.details["archive_through"] = json!("2026-12-14"),
            13 => req.details["archive_through"] = Value::Null,
            _ => archive.0[3].size = 0,
        }
        let bucket = Memory::default();
        write_start(&bucket, &start).await.expect("start");
        assert_eq!(
            from_fixture(&bucket, &archive, cursors, &req).await,
            Err(ManifestWriteError::Arguments),
            "{mode}"
        );
        assert_eq!(bucket.keys().len(), 1);
    }
}

#[tokio::test]
async fn legacy_backup_remains_visible_but_has_no_trusted_bounds() {
    let (start, mut request, archive, cursor) = fixture();
    request.details = json!({"day":"2026-12-15"});
    let evidence = Evidence {
        original: Memory::default(),
        current: Memory::default(),
    };
    for bucket in [&evidence.original, &evidence.current] {
        write_start(bucket, &start).await.expect("start");
        write_done(bucket, &archive, cursor.clone(), &request)
            .await
            .expect("done");
    }
    let now = request.now;
    let plan = choose(
        &read_points(&evidence, Store::Ledger).await.expect("points"),
        now,
        now,
    );
    assert!(plan.ledger.is_some());
    assert!(LedgerCopy::read(&evidence, &plan, now).await.is_err());
}

struct Concurrent<'a> {
    evidence: &'a Evidence,
    extra: &'a Memory,
    archive: &'a Archive,
}
impl metrilark_storage::backup_store::VersionedSource for Concurrent<'_> {
    fn digest_version<'a>(
        &'a self,
        key: &'a str,
        version: Option<&'a str>,
    ) -> BucketFuture<'a, Option<ObjectDigest>> {
        let update = self.extra.0.lock().expect("lock").clone();
        for bucket in [&self.evidence.current, &self.evidence.original] {
            bucket.0.lock().expect("lock").extend(update.clone());
        }
        self.archive.digest_version(key, version)
    }
}

#[tokio::test]
async fn planned_selection_checks_retained_versions_and_refuses_a_moving_winner() {
    use crate::backup::ledger::PlannedLedger;
    let (mut start, mut request, archive, cursor) = fixture();
    let evidence = Evidence {
        original: Memory::default(),
        current: Memory::default(),
    };
    let now = request.now;
    for bucket in [&evidence.original, &evidence.current] {
        write_start(bucket, &start).await.expect("start");
        from_fixture(bucket, &archive, cursor.clone(), &request)
            .await
            .expect("done");
    }
    let later = now + chrono::Duration::minutes(1);
    assert!(
        PlannedLedger::select(&evidence, &archive, later, now)
            .await
            .is_err()
    );
    assert!(
        PlannedLedger::select(&evidence, &Archive(vec![]), now, now)
            .await
            .is_err()
    );
    let original = PlannedLedger::select(&evidence, &archive, now, now)
        .await
        .expect("selected");
    assert_eq!(original.copy().pin().point.backup_id, "range-1");
    let extra = Memory::default();
    start.backup_id = "range-2".into();
    request.backup_id = start.backup_id.clone();
    request.now = later;
    write_start(&extra, &start).await.expect("start");
    from_fixture(&extra, &archive, cursor, &request)
        .await
        .expect("new point");
    let concurrent = Concurrent {
        evidence: &evidence,
        extra: &extra,
        archive: &archive,
    };
    assert_eq!(
        PlannedLedger::select(&evidence, &concurrent, later, later)
            .await
            .expect_err("changed winner"),
        "manifest_changed"
    );
    let newest = PlannedLedger::select(&evidence, &archive, later, later)
        .await
        .expect("stable");
    assert_eq!(newest.copy().pin().point.backup_id, "range-2");
    let earlier = PlannedLedger::select(&evidence, &archive, now, later)
        .await
        .expect("old target");
    assert_eq!(earlier.copy().pin(), original.copy().pin());
}

// Construct historical catalog entries independently of the public
// wrapper. The publisher validates these fields again before writing.
async fn from_fixture(
    evidence: &Memory,
    source: &Archive,
    cursors: Cursors,
    req: &DoneRequest,
) -> Result<DoneManifest, ManifestWriteError> {
    let start = read_start(evidence, req).await?;
    let objects = source.0.iter().cloned().map(entry).collect();
    finish(
        evidence,
        start,
        objects,
        cursors,
        req.details.clone(),
        req.now,
        None,
    )
    .await
}

#[tokio::test]
async fn wrapper_cannot_claim_a_range_even_if_the_files_match() {
    let (start, request, archive, cursor) = fixture();
    let bucket = Memory::default();
    write_start(&bucket, &start).await.expect("start");
    assert_eq!(
        write_done(&bucket, &archive, cursor, &request).await,
        Err(ManifestWriteError::Arguments)
    );
    assert_eq!(bucket.keys().len(), 1);
}

#[tokio::test]
async fn only_a_provably_unfinished_start_can_be_skipped() {
    let (mut start, request, archive, cursor) = fixture();
    let evidence = Evidence {
        original: Memory::default(),
        current: Memory::default(),
    };
    for bucket in [&evidence.original, &evidence.current] {
        write_start(bucket, &start).await.expect("first");
        from_fixture(bucket, &archive, cursor.clone(), &request)
            .await
            .expect("finished");
    }
    let existing = start_key(Store::Ledger, &start.backup_id);
    start.backup_id = "interrupted".to_owned();
    for bucket in [&evidence.original, &evidence.current] {
        write_start(bucket, &start).await.expect("unfinished");
    }
    let read = async || read_points(&evidence, Store::Ledger).await;
    assert_eq!(read().await.expect("only completed copy").len(), 1);
    let hidden = done_key(Store::Ledger, &start.backup_id);
    evidence
        .original
        .put_new(&hidden, b"lost".to_vec())
        .await
        .expect("prior completion");
    assert_eq!(read().await, Err("ledger_catalog_unconfirmed"));
    evidence.original.0.lock().expect("lock").remove(&hidden);
    let pending = start_key(Store::Ledger, &start.backup_id);
    let bytes = evidence
        .current
        .0
        .lock()
        .expect("lock")
        .get(&pending)
        .expect("start")
        .clone();
    let mut bad = bytes.clone();
    bad.push(b' ');
    evidence
        .current
        .0
        .lock()
        .expect("lock")
        .insert(pending.clone(), bad);
    assert_eq!(read().await, Err("ledger_catalog_unconfirmed"));
    evidence
        .current
        .0
        .lock()
        .expect("lock")
        .insert(pending, bytes);
    assert_eq!(read().await.expect("normal again").len(), 1);
    evidence.current.0.lock().expect("lock").remove(&existing);
    assert_eq!(read().await, Err("ledger_catalog_unconfirmed"));
}
