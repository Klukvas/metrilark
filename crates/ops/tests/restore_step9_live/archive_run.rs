//! Use the same versioned objects before and after the database replacement.
use super::archive_bucket::{Bucket, Clients, Fault};
use super::*;
use metrilark_metering::archive::done_key;
#[path = "archive_handoff.rs"]
mod handoff;
#[path = "archive_isolated.rs"]
mod isolated;
use metrilark_ops::backup::{
    ManifestWriteError,
    ledger::PlannedLedger,
    manifest::{StartManifest, Store, done_key as copy_done},
    write_scheduled_ledger, write_start,
};
use metrilark_ops::host::{
    Node,
    cut_store::selection::{self, Retained},
};
use metrilark_ops::restore::cp_restore::{RestoreReader, ledger::archive_load::ArchivePlan};
use std::env;

pub const PORT: &str = "METRILARK_TEST_ARCHIVE_PORT";

pub(super) async fn journal() -> PgPool {
    journal_at(
        env::var("METRILARK_TEST_STEP9_PORT")
            .unwrap()
            .parse()
            .unwrap(),
    )
    .await
}

pub(super) async fn journal_at(port: u16) -> PgPool {
    journal_pool(port, 1).await
}

pub(super) async fn journal_pair() -> PgPool {
    journal_pool(
        env::var("METRILARK_TEST_STEP9_PORT")
            .unwrap()
            .parse()
            .unwrap(),
        2,
    )
    .await
}

async fn journal_pool(port: u16, connections: u32) -> PgPool {
    let db = env::var("METRILARK_TEST_STEP9_DATABASE").unwrap();
    assert!(db.starts_with("step9_"));
    let opts = PgConnectOptions::new_without_pgpass()
        .host("127.0.0.1")
        .port(port)
        .username("failover")
        .database(&db)
        .password(&env::var("METRILARK_TEST_STEP9_PASSWORD").unwrap());
    PgPoolOptions::new()
        .max_connections(connections)
        .connect_with(opts)
        .await
        .unwrap()
}

pub(super) async fn check(db: &PgPool, day: NaiveDate) -> (Bucket, PlannedLedger) {
    let sealed = day.and_hms_opt(23, 0, 0).unwrap().and_utc();
    sqlx::query("INSERT INTO usage_ledger VALUES($1,$2,'production','public_browser','billable',1,$3,5,now())")
        .bind(id(7)).bind(id(9)).bind(sealed).execute(db).await.unwrap();
    sqlx::query("UPDATE public.ledger_cursor SET sealed_until=$1 WHERE epoch=1")
        .bind(sealed)
        .execute(db)
        .await
        .unwrap();
    let isolated = if env::var("METRILARK_TEST_ISOLATED_ARCHIVE").as_deref() == Ok("yes") {
        // The extra project is already sealed in the backup but absent in
        // the restored database. The archive loader must supply this row.
        crate::ledger_comparison::register_control_project(db).await;
        sqlx::query("INSERT INTO usage_ledger VALUES($1,$2,'production','public_browser','billable',1,$3,4,now())")
            .bind(id(7)).bind(id(19)).bind(fixture_hour(12)).execute(db).await.unwrap();
        Some(Box::pin(isolated::exercise(db, day)).await)
    } else {
        None
    };
    let read = login(db, "cp_restore").await;
    let restore = RestoreReader::new(read.clone());
    let journal = journal().await;
    let bucket = Bucket::start();
    let clients = Clients::new(bucket.port);
    let start = StartManifest {
        backup_id: "scheduled".into(),
        store: Store::Ledger,
        tool: "test".into(),
        tool_version: "1".into(),
        app_git_sha: "01234567".into(),
        started_at: Utc::now(),
    };
    write_start(&clients.evidence, &start).await.unwrap();
    let first = day - Duration::days(13);
    let run = Box::pin(handoff::exercise(
        db, &bucket, &clients, &restore, &journal, &start,
    ))
    .await;
    assert_eq!(run.sealed_until(), sealed);
    assert_eq!((run.from_day(), run.through_day()), (first, day));
    let publish = async || {
        Box::pin(write_scheduled_ledger(
            &clients.evidence,
            &clients.archive,
            &restore,
            &journal,
            &start,
            &run,
        ))
        .await
    };
    let done_key_copy = copy_done(Store::Ledger, &start.backup_id);
    for (key, fault) in [
        (done_key(first), Fault::Missing),
        (object_key(first), Fault::MissingVersion),
        (object_key(first), Fault::WrongVersion),
        (done_key(first), Fault::Later),
        (object_key(first), Fault::Changed),
        (object_key(first), Fault::Corrupt),
        (done_key(first), Fault::Drift),
        (object_key(day), Fault::Missing),
    ] {
        bucket.fault(Some((key, fault)));
        assert_eq!(
            publish().await,
            Err(ManifestWriteError::Unconfirmed),
            "{fault:?}"
        );
        assert!(bucket.visits() > 0);
        if fault == Fault::Drift {
            assert_eq!(bucket.visits(), 6);
        }
        assert_eq!(bucket.count(), 30);
    }
    bucket.fault(None);
    sqlx::query("UPDATE public.ledger_cursor SET sealed_until=$1 WHERE epoch=1")
        .bind(sealed - Duration::hours(1))
        .execute(db)
        .await
        .unwrap();
    assert_eq!(publish().await, Err(ManifestWriteError::Unconfirmed));
    sqlx::query("UPDATE public.ledger_cursor SET sealed_until=$1 WHERE epoch=1")
        .bind(sealed)
        .execute(db)
        .await
        .unwrap();
    assert_eq!(bucket.count(), 30);
    if env::var_os("METRILARK_TEST_PITR_SOCKET").is_some() {
        bucket.fault(Some((done_key_copy, Fault::LostPut)));
        assert!(matches!(
            publish().await,
            Err(ManifestWriteError::Bucket(_) | ManifestWriteError::AlreadyWritten)
        ));
    } else {
        let done = publish().await.unwrap();
        assert_eq!(done.objects.len(), 28);
        assert!(
            done.objects
                .iter()
                .all(|obj| obj.version_id.as_deref() == Some("first"))
        );
        assert_eq!(
            done.details,
            json!({"archive_from":first,"archive_through":day})
        );
    }
    assert_eq!(bucket.count(), 31);
    bucket.fault(None);
    assert_eq!(publish().await, Err(ManifestWriteError::AlreadyWritten));
    assert_eq!(bucket.count(), 31);
    let now = Utc::now();
    for fault in [
        Fault::RepeatToken,
        Fault::IncompleteListing,
        Fault::SwappedPrefix,
    ] {
        bucket.fault(Some(("manifests/ledger/".into(), fault)));
        assert_eq!(
            Box::pin(PlannedLedger::select(
                &clients.evidence,
                &clients.versions,
                now,
                now
            ))
            .await
            .unwrap_err(),
            "manifest_list_failed"
        );
        assert_eq!(bucket.visits(), 2);
        assert_eq!(bucket.count(), 31);
    }
    for (key, fault) in [
        ("manifests/ledger/", Fault::HiddenCompletion),
        (
            "manifests/ledger/scheduled-other.start.json",
            Fault::Changed,
        ),
    ] {
        bucket.fault(Some((key.to_owned(), fault)));
        assert_eq!(
            Box::pin(PlannedLedger::select(
                &clients.evidence,
                &clients.versions,
                now,
                now
            ))
            .await
            .unwrap_err(),
            "ledger_catalog_unconfirmed"
        );
        assert!(bucket.visits() > 0);
        assert_eq!(bucket.count(), 31);
    }
    bucket.fault(None);
    let chosen = Box::pin(PlannedLedger::select(
        &clients.evidence,
        &clients.versions,
        now,
        now,
    ))
    .await
    .unwrap();
    assert_eq!(
        (chosen.copy().pin().from, chosen.copy().pin().through),
        (first, day)
    );
    bucket.freeze();
    read.close().await;
    journal.close().await;
    isolated.unwrap_or((bucket, chosen))
}

pub(super) async fn resume(
    node: &Node,
    standby: &Node,
    db: &PgPool,
    peers: &metrilark_ops::fencing::node::SshNodes,
) -> (Retained, ArchivePlan) {
    let clients = Clients::new(env::var(PORT).unwrap().parse().unwrap());
    let restore = login(db, "cp_restore").await;
    let seal = RestoreReader::new(restore.clone())
        .ledger_cursor()
        .await
        .unwrap()
        .unwrap()
        .sealed_until
        .unwrap();
    restore.close().await;
    let reopen = async || {
        Box::pin(selection::reopen_pair(
            node,
            standby,
            id(76),
            &clients.evidence,
            &clients.versions,
            &clients.archive,
        ))
        .await
    };
    let remote = async || {
        Box::pin(selection::wire::inspect_remote(
            peers,
            id(76),
            &clients.evidence,
            &clients.versions,
            &clients.archive,
        ))
        .await
    };
    let observed = remote().await.unwrap();
    let surviving = selection::standby_pin(standby, id(76)).unwrap();
    assert_eq!(
        surviving.point.backup_id,
        if env::var_os("METRILARK_TEST_ISOLATED_SELECTION").is_some() {
            "isolated"
        } else {
            "scheduled"
        }
    );
    assert!(
        Box::pin(selection::reopen(
            node,
            id(76),
            &clients.evidence,
            &clients.versions,
            &clients.archive
        ))
        .await
        .is_err()
    );
    assert_eq!(observed, surviving);
    for name in ["store-initial", "store-standby"] {
        std::fs::rename(name, "offline-peer").unwrap();
        assert!(reopen().await.is_err());
        assert!(remote().await.is_err());
        if name == "store-initial" {
            assert_eq!(selection::standby_pin(standby, id(76)).unwrap(), surviving);
        } else {
            assert!(selection::standby_pin(standby, id(76)).is_err());
        }
        assert!(!std::fs::exists(name).unwrap());
        std::fs::rename("offline-peer", name).unwrap();
    }
    for host in [node, standby] {
        use std::{fs, os::unix::fs::PermissionsExt};
        let path = host.state_dir.join("ledger-registration/manifest.json");
        let saved = path.with_extension("before");
        fs::rename(&path, &saved).unwrap();
        assert!(reopen().await.is_err());
        fs::write(&path, serde_json::to_vec(&Uuid::new_v4()).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        assert!(reopen().await.is_err());
        assert!(remote().await.is_err());
        fs::rename(saved, path).unwrap();
    }
    let eligible = standby.record().unwrap().unwrap();
    for fault in 0..5 {
        let mut wrong = eligible.clone();
        match fault {
            0 => wrong.assignment = Some(Uuid::new_v4()),
            1 => wrong.volume_incarnation = Uuid::new_v4(),
            2 => wrong.activation = Uuid::new_v4(),
            3 => wrong.receipt_sha256 = "ac".repeat(32),
            _ => wrong.registered_lsn = Some("0/2".into()),
        }
        standby.store().lock().unwrap().replace(&wrong).unwrap();
        assert!(reopen().await.is_err());
        assert!(remote().await.is_err());
        assert!(selection::standby_pin(standby, id(76)).is_err());
    }
    standby.store().lock().unwrap().replace(&eligible).unwrap();
    // Lose both halves before the first cut. The entire catalog is
    // intact, but a fresh selection is forbidden after replacement.
    let slot = std::path::Path::new("store-initial/state/slot_a");
    let paths = ["ledger-choices", "ledger-choice-pins"]
        .map(|space| slot.join(space).join(id(76).to_string()));
    for path in &paths {
        std::fs::rename(path, path.with_extension("offline")).unwrap();
    }
    assert!(reopen().await.is_err());
    assert!(remote().await.is_err());
    for path in &paths {
        assert!(!path.try_exists().unwrap());
        std::fs::rename(path.with_extension("offline"), path).unwrap();
    }
    let record = node.store().lock().unwrap().read().unwrap().unwrap();
    let mut stale = record.clone();
    stale.volume_incarnation = Uuid::new_v4();
    node.store().lock().unwrap().replace(&stale).unwrap();
    assert!(reopen().await.is_err());
    assert!(remote().await.is_err());
    node.store().lock().unwrap().replace(&record).unwrap();
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM operator_event WHERE action='restore.run'"
        )
        .await,
        0
    );
    assert_eq!(count(db, "SELECT count(*) FROM usage_ledger").await, 1);
    assert_eq!(remote().await.unwrap(), observed);
    let retained = reopen().await.unwrap();
    assert_eq!(retained.copy().pin(), &surviving);
    std::fs::rename("store-standby", "offline-peer").unwrap();
    assert!(retained.load_plan(&clients.archive, seal).await.is_err());
    std::fs::rename("offline-peer", "store-standby").unwrap();
    let start = retained
        .copy()
        .pin()
        .from
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();
    assert!(
        retained
            .load_plan(&clients.archive, start - Duration::hours(2))
            .await
            .is_err()
    );
    let plan = retained
        .load_plan(&clients.archive, seal)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(plan.days.len(), 2);
    let total = if crate::ledger_comparison::paired() {
        21
    } else {
        17
    };
    assert_eq!(plan.totals.get(&id(7)), Some(&total));
    (retained, plan)
}
