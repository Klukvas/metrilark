//! The selection made before control-plane replacement must survive
//! replay. Every operator attempt starts with a fresh cut and both peers.
use super::*;
use crate::{archive_bucket::Clients, archive_run};
use metrilark_ops::restore::verify::ledger::LiveObservation;
use metrilark_storage::backup_store::{BucketFuture, ObjectDigest, VersionedSource};

struct Replaced<'a>(&'a dyn VersionedSource);

impl VersionedSource for Replaced<'_> {
    fn digest_version<'a>(
        &'a self,
        key: &'a str,
        version: Option<&'a str>,
    ) -> BucketFuture<'a, Option<ObjectDigest>> {
        Box::pin(async move {
            let mut found = self.0.digest_version(key, version).await?.unwrap();
            assert_eq!(found.version_id.as_deref(), version);
            found.version_id = Some("replaced".to_owned());
            Ok(Some(found))
        })
    }
}

pub(super) struct AfterReplay<'a> {
    pub capture: restore_capture::Capture,
    pub source: &'a HeldSource,
    pub window: &'a WindowConsistency,
}

async fn installed_pin(db: &PgPool, operation: Uuid, port: u16, day: chrono::NaiveDate) {
    assert_eq!(operation, id(76));
    let installed = origin::preflight::Installed::open_audit(db, port).await;
    let events = async || {
        sqlx::query_as::<_, (Uuid, Value)>("SELECT id,details FROM operator_event ORDER BY id")
            .fetch_all(db)
            .await
            .unwrap()
    };
    let server = Box::pin(installed.audit_loopback(
        operation,
        async |op| installed.pin_archive(op, false).await,
        &events,
    ))
    .await;
    let before = events().await;
    installed.pin_archive(id(977), false).await;
    fs::write(
        "compare-target",
        metrilark_metering::archive::object_key(day),
    )
    .unwrap();
    fs::write("compare-interrupt", "version").unwrap();
    installed.pin_archive(operation, false).await;
    assert_eq!(fs::read_to_string("compare-hit").unwrap(), "version");
    fs::remove_file("compare-hit").unwrap();
    assert_eq!(events().await, before);

    let original: Vec<u8> = sqlx::query_scalar(
        "SELECT receipt_sha256 FROM ledger_rebase_operation WHERE operation_id=$1",
    )
    .bind(operation)
    .fetch_one(db)
    .await
    .unwrap();
    let replace = async |bytes: &[u8]| {
        let updated = sqlx::query(
            "UPDATE ledger_rebase_operation SET receipt_sha256=$1 WHERE operation_id=$2",
        )
        .bind(bytes)
        .bind(operation)
        .execute(db)
        .await
        .unwrap();
        assert_eq!(updated.rows_affected(), 1);
    };
    let mut changed = original.clone();
    changed[0] ^= 1;
    replace(&changed).await;
    installed.pin_archive(operation, false).await;
    replace(&original).await;
    assert_eq!(events().await, before);

    fs::write("worker-guard", b"").unwrap();
    for point in ["before-b", "after-a"] {
        fs::write("commit-drop", point).unwrap();
        installed.pin_archive(operation, false).await;
        assert_eq!(fs::read_to_string("commit-hit").unwrap(), point);
        fs::remove_file("commit-hit").unwrap();
        fs::remove_file("commit-drop").unwrap();
        if point == "before-b" {
            assert_eq!(events().await, before);
        }
    }
    fs::remove_file("worker-guard").unwrap();
    let committed = events().await;
    assert_eq!(committed.len(), before.len() + 1);
    assert!(before.iter().all(|row| committed.contains(row)));
    assert_eq!(
        committed
            .iter()
            .filter(|(_, row)| row["step"] == "9.archive")
            .count(),
        1
    );
    // Even a byte-identical replacement during the object read is not
    // the same audit event. Release the blocked reader after the swap.
    let old = committed
        .iter()
        .find(|(_, d)| d["step"] == "9.archive")
        .unwrap()
        .0;
    fs::write("compare-interrupt", "rebind").unwrap();
    let swap = async {
        while !fs::exists("compare-hit").unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let fresh: Uuid =
            sqlx::query_scalar("UPDATE operator_event SET id=uuidv7() WHERE id=$1 RETURNING id")
                .bind(old)
                .fetch_one(db)
                .await
                .unwrap();
        fs::write("rebind-done", b"").unwrap();
        fresh
    };
    let (_, fresh) = tokio::time::timeout(std::time::Duration::from_secs(22), async {
        tokio::join!(
            Box::pin(installed.pin_archive(operation, false)),
            Box::pin(swap)
        )
    })
    .await
    .unwrap();
    assert_ne!(fresh, old);
    sqlx::query("UPDATE operator_event SET id=$1 WHERE id=$2")
        .bind(old)
        .bind(fresh)
        .execute(db)
        .await
        .unwrap();
    for file in ["compare-hit", "rebind-done", "compare-target"] {
        fs::remove_file(file).unwrap();
    }
    assert_eq!(events().await, committed);
    installed.pin_archive(operation, true).await;
    assert_eq!(events().await, committed);
    if let Some(server) = server {
        origin::preflight::stop_loopback(server).await;
        installed.pin_archive(operation, false).await;
        assert_eq!(events().await, committed);
        writeln!(std::io::stdout().lock(), "loopback OpenSSH Archive passed").unwrap();
    }
    drop(installed);
    crate::login(db, "cp_failover").await.close().await;
    writeln!(
        std::io::stdout().lock(),
        "installed archive pin retry passed"
    )
    .unwrap();
}

pub(super) async fn run(
    db: &PgPool,
    f: &live::Fixture,
    peers: &SshNodes,
    files: &Files,
    op: &Operation,
    snapshot: AfterReplay<'_>,
    exposure: ReceiptRef,
) {
    let id = op.operation_id;
    let selected = f.ledger.get().unwrap();
    let stored = f.operation(id).stored;
    let cp = Failover::new(login(db, "cp_failover").await);
    let port = env::var(archive_run::PORT).unwrap().parse().unwrap();
    let clients = Clients::new(port);
    let events = async || {
        count(
            db,
            "SELECT count(*) FROM operator_event WHERE details->>'step'='9.archive'",
        )
        .await
    };
    assert_eq!(events().await, 0);
    assert!(cp.pin_live_archive(id, selected).await.is_err());
    let pin = async || Box::pin(cp.pin_registered_archive(&stored, peers)).await;
    let inspect = async || {
        Box::pin(cp.reopen_registered_archive(&stored, peers, &clients.evidence, &clients.versions))
            .await
    };
    let key = peers.known_hosts(Slot::B);
    let saved = key.with_extension("prior");
    fs::rename(&key, &saved).unwrap();
    assert!(pin().await.is_err());
    fs::rename(&saved, &key).unwrap();
    for fault in ["before-a", "before-b", "after-b"] {
        if fault == "after-b"
            && env::var("METRILARK_TEST_ISOLATED_SELECTION").as_deref() == Ok("yes")
        {
            Box::pin(installed_pin(db, id, port, selected.copy().pin().from)).await;
        }
        fs::write("commit-drop", fault).unwrap();
        assert!(pin().await.is_err());
        fs::remove_file("commit-drop").unwrap();
        assert_eq!(fs::read_to_string("commit-hit").unwrap(), fault);
        fs::remove_file("commit-hit").unwrap();
        assert_eq!(events().await, i64::from(fault == "after-b"));
    }
    pin().await.unwrap();
    assert_eq!(events().await, 1);
    assert!(
        Box::pin(cp.reopen_live_archive(id, &clients.evidence, chrono::Utc::now()))
            .await
            .is_err()
    );
    let standby = origin::original_standby();
    let file = standby
        .state_dir
        .join("ledger-choice-pins")
        .join(id.to_string());
    let offline = file.with_extension("offline");
    fs::rename(&file, &offline).unwrap();
    assert!(inspect().await.is_err());
    let mut changed = fs::read(&offline).unwrap();
    changed[0] ^= 1;
    fs::write(&file, changed).unwrap();
    fs::set_permissions(&file, fs::metadata(&offline).unwrap().permissions()).unwrap();
    assert!(inspect().await.is_err());
    fs::remove_file(&file).unwrap();
    fs::rename(&offline, &file).unwrap();
    let copy = inspect().await.unwrap();
    assert_eq!(copy.pin(), selected.copy().pin());
    assert!(
        Box::pin(cp.reopen_registered_archive(
            &stored,
            peers,
            &clients.evidence,
            &Replaced(&clients.versions)
        ))
        .await
        .is_err()
    );
    let writer = login(db, "ledger_writer").await;
    let inventory = restore_capture::capture_inventory(
        &writer,
        &snapshot.capture.request,
        copy.pin().from,
        copy.pin().through,
    )
    .await
    .unwrap();
    writer.close().await;
    assert_eq!(inventory.capture().digest, snapshot.capture.digest);
    let seen = Box::pin(LiveObservation::prepare(
        &cp,
        &clients.archive,
        &copy,
        inventory,
        snapshot.source.clone(),
        snapshot.window.clone(),
    ))
    .await
    .unwrap();
    assert_eq!(seen.archive_pin(), copy.pin());
    assert_eq!(seen.inventory().archive_digests.len(), 14);
    assert_eq!(events().await, 1);
    if env::var_os("METRILARK_TEST_ISOLATED_SELECTION").is_some() {
        Box::pin(pair::host::selected(
            files, db, op, f, peers, &seen, exposure,
        ))
        .await;
    }
}
