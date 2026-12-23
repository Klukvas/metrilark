use super::*;
use metrilark_ops::restore::cp_failover::Failover;
use metrilark_ops::restore::cp_restore::ledger::archive_load::{ArchivePlan, CpArchiveLoader};
use std::collections::BTreeMap;

async fn checkpoint(archive: bool, empty: bool) {
    let database = Database::new().await;
    let db = &database.admin;
    let req = populated_hours(db).await;
    let expected = if empty { 0 } else { 2 };
    if empty {
        super::super::execute(db, "UPDATE usage_open SET units=7 WHERE hour_utc='2026-01-01 12:00Z' AND bill_class='billable'").await;
        sqlx::query(
            "INSERT INTO usage_open VALUES($1,$2,'production','trusted_server','billable',1,$3,5)",
        )
        .bind(id(7))
        .bind(id(9))
        .bind(req.from_hour + Duration::hours(1))
        .execute(db)
        .await
        .unwrap();
    }
    let writer = login(db, "ledger_writer").await;
    let restore = login(db, "cp_restore").await;
    let audit = login(db, "cp_failover").await;
    let cp = Failover::new(audit.clone());
    ordinary_seal(&writer, req.from_hour + Duration::hours(1)).await;
    let seal = recovery_seal(&writer).await.unwrap();
    let (op, journal) = operation(&seal);
    let files = Files::new(&op);
    let store = files.store();
    let source = inputs(&files, &op, &seal);
    let pre = BeforeArchive::check(&op, &seal, &journal, &[], &source, id(77)).unwrap();
    let list = ArchivePlan {
        days: vec![super::super::archived_day()],
        totals: BTreeMap::from([(id(0xdead), 5)]),
    };
    let plan = archive.then_some(&list);
    assert!(cp.pin_gap(&store, &op, &pre, plan).await.is_err());
    cp.pause_for_restore("restore_test").await.unwrap();
    assert!(
        Failover::new(restore.clone())
            .pin_gap(&store, &op, &pre, plan)
            .await
            .is_err()
    );
    assert!(
        Failover::for_failover(audit.clone(), op.operation_id)
            .pin_gap(&store, &op, &pre, plan)
            .await
            .is_err()
    );
    assert!(cp.resume_gap(&store, &op).await.is_err());
    let other_pool = login(db, "cp_failover").await;
    let other = Failover::new(other_pool.clone());
    let (one, two) = tokio::join!(
        cp.pin_gap(&store, &op, &pre, plan),
        other.pin_gap(&store, &op, &pre, plan)
    );
    let run = one.unwrap();
    assert!(cp.gap_status(id(478)).await.is_err());
    let status = cp.gap_status(op.operation_id).await.unwrap();
    assert_eq!(status.stage, "before");
    assert_eq!(status.archive_planned, archive);
    assert_eq!(status.inserted, None);
    two.unwrap();
    other_pool.close().await;
    assert!(
        cp.pin_gap(&store, &op, &pre, (!archive).then_some(&list))
            .await
            .is_err()
    );
    let mut sink = CpGapWriter::new(restore.clone());
    assert!(run.apply(&store, &mut sink).await.is_err());
    let mut loader = CpArchiveLoader::new(restore.clone());
    let mut changed = list.clone();
    changed.days[0].usage[0]["environment_id"] = serde_json::json!(id(9));
    assert!(run.load(&store, Some(&changed), &mut loader).await.is_err());
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM ledger_gap WHERE actor='ledger_archive_load'"
        )
        .await,
        0
    );
    run.load(&store, plan, &mut loader).await.unwrap();
    let status = cp.gap_status(op.operation_id).await.unwrap();
    assert_eq!(status.stage, "loaded");
    assert_eq!(status.skipped, Some(i64::from(archive)));
    run.load(&store, plan, &mut loader).await.unwrap();
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM ledger_gap WHERE actor='ledger_archive_load'"
        )
        .await,
        i64::from(archive)
    );
    assert!(run.apply(&store, &mut sink).await.is_err());
    let entry:serde_json::Value=sqlx::query_scalar("SELECT details FROM operator_event WHERE action='restore.run' AND details->>'step'='9' ORDER BY id DESC LIMIT 1").fetch_one(db).await.unwrap();
    let receipt = serde_json::from_value(entry["result"]["stage"]["archive"].clone()).unwrap();
    let (original, seal) = BeforeArchive::resume(&store, &op, pre.pin()).unwrap();
    let pass = original.after_archive(&store, pre.pin(), receipt).unwrap();
    let bytes = worker(&writer, &pass, &seal, true).await;
    let _ = files.save(
        &op,
        ArtifactKind::SeedGapActuals,
        op.source.cp_cursor,
        &bytes,
    );
    // Loss of the worker reply before the independent pin is committed.
    let resumed = cp.resume_gap(&store, &op).await.unwrap();
    resumed
        .capture(&store, |_| async { panic!("second fetch") })
        .await
        .unwrap();
    let status = cp.gap_status(op.operation_id).await.unwrap();
    assert_eq!((status.stage, status.adjustments), ("captured", None));
    if !archive && !empty {
        // Stop the second helper after the first one committed. Corrupt
        // the surviving event and ensure no further writes are attempted.
        super::super::execute(db, "ALTER TABLE operator_event ADD CONSTRAINT stop_second CHECK (details->>'helper' IS DISTINCT FROM 'ledger_restore_gap' OR details->>'units' <> '5') NOT VALID").await;
        assert!(resumed.apply(&store, &mut sink).await.is_err());
        assert_eq!(
            count(db, "SELECT count(*) FROM ledger_restore_gap_operation").await,
            1
        );
        super::super::execute(db, "ALTER TABLE operator_event DROP CONSTRAINT stop_second").await;
        super::super::execute(db, "UPDATE operator_event SET details=jsonb_set(details,'{units}', '8') WHERE details->>'helper'='ledger_restore_gap'").await;
        assert!(resumed.apply(&store, &mut sink).await.is_err());
        assert_eq!(
            count(db, "SELECT count(*) FROM ledger_restore_gap_operation").await,
            1
        );
        super::super::execute(db, "UPDATE operator_event SET details=jsonb_set(details,'{units}', '4') WHERE details->>'helper'='ledger_restore_gap'").await;
        super::super::execute(db, "UPDATE operator_event SET details=jsonb_set(details,'{adjustment_id}', to_jsonb(gen_random_uuid())) WHERE details->>'helper'='ledger_restore_gap'").await;
        assert!(resumed.apply(&store, &mut sink).await.is_err());
        assert_eq!(
            count(db, "SELECT count(*) FROM ledger_restore_gap_operation").await,
            1
        );
        super::super::execute(db, "UPDATE operator_event SET details=jsonb_set(details,'{adjustment_id}', (SELECT to_jsonb(adjustment_id) FROM ledger_restore_gap_operation)) WHERE details->>'helper'='ledger_restore_gap'").await;
    }
    // Force a failure only in the final audit transaction. The helpers
    // have already committed in separate sessions when the insert fails.
    super::super::execute(db, "ALTER TABLE operator_event ADD CONSTRAINT stop_final CHECK ((details#>>'{result,stage,kind}') IS DISTINCT FROM 'applied') NOT VALID").await;
    assert!(resumed.apply(&store, &mut sink).await.is_err());
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_restore_gap_operation").await,
        expected
    );
    let status = cp.gap_status(op.operation_id).await.unwrap();
    assert_eq!((status.stage, status.adjustments), ("captured", None));
    super::super::execute(db, "ALTER TABLE operator_event DROP CONSTRAINT stop_final").await;
    let resumed = cp.resume_gap(&files.store(), &op).await.unwrap();
    let ids = resumed.apply(&store, &mut sink).await.unwrap();
    assert_eq!(ids.len(), expected as usize);
    let status = cp.gap_status(op.operation_id).await.unwrap();
    assert_eq!(
        (status.stage, status.adjustments),
        ("applied", Some(expected as u64))
    );
    let resumed = cp.resume_gap(&files.store(), &op).await.unwrap();
    resumed
        .capture(&files.store(), |_| async { panic!("late fetch") })
        .await
        .unwrap();
    assert_eq!(resumed.apply(&files.store(), &mut sink).await.unwrap(), ids);
    assert_eq!(count(db,"SELECT count(*) FROM operator_event WHERE action='restore.run' AND details->>'step'='9'").await,4);
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_restore_gap_operation").await,
        expected
    );
    if empty {
        super::super::execute(db,"UPDATE operator_event SET details=jsonb_set(details,'{result,stage,adjustments}', '1') WHERE details#>>'{result,stage,kind}'='applied'").await;
        assert!(cp.gap_status(op.operation_id).await.is_err());
    } else if archive {
        use metrilark_ops::restore::cp_restore::ledger::archive_load::ArchiveLoader;
        // Even an extra helper call with the same object changes the
        // frozen history once the completion receipt exists.
        assert!(loader.load(&list.days[0]).await.is_err());
        assert!(cp.resume_gap(&store, &op).await.is_ok());
        super::super::execute(db, "UPDATE operator_event SET details=jsonb_set(details,'{units}', '8') WHERE details->>'helper'='ledger_restore_gap' AND details->>'units'='4'").await;
        assert!(cp.gap_status(op.operation_id).await.is_err());
        assert!(resumed.apply(&store, &mut sink).await.is_err());
        super::super::execute(db, "UPDATE operator_event SET details=jsonb_set(details,'{units}', '4') WHERE details->>'helper'='ledger_restore_gap' AND details->>'units'='8'").await;
        assert!(cp.gap_status(op.operation_id).await.is_ok());
        // A forged audit event must still fail closed.
        super::super::execute(db,"INSERT INTO operator_event(actor_kind,target_type,action,details) SELECT actor_kind,target_type,action,details FROM operator_event WHERE details->>'helper'='ledger_archive_load' LIMIT 1").await;
        assert!(cp.resume_gap(&store, &op).await.is_err());
        assert!(resumed.apply(&store, &mut sink).await.is_err());
        cp.pause_for_restore("second_restore").await.unwrap();
        assert!(cp.pin_gap(&store, &op, &pre, plan).await.is_err());
    } else {
        super::super::execute(db,"UPDATE operator_event SET details=jsonb_set(details,'{result,stage,receipt,receipt_id}',to_jsonb(gen_random_uuid())) WHERE details->'result'->'stage'->>'kind'='captured'").await;
        assert!(resumed.apply(&store, &mut sink).await.is_err());
        assert!(
            resumed
                .capture(&store, |_| async { panic!("replacement") })
                .await
                .is_err()
        );
        cp.record_step("12", serde_json::json!({})).await.unwrap();
    }
    assert!(cp.resume_gap(&store, &op).await.is_err());
    assert!(resumed.load(&store, plan, &mut loader).await.is_err());
    assert!(resumed.apply(&store, &mut sink).await.is_err());
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_restore_gap_operation").await,
        expected
    );
    writer.close().await;
    restore.close().await;
    audit.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn audit_rejects_replaced_actuals_and_later_steps() {
    checkpoint(false, false).await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn audit_binds_the_archive_and_refuses_a_second_pause() {
    checkpoint(true, false).await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn committed_archive_day_survives_lost_reply_and_pause_cannot_be_replaced() {
    committed_day(false).await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn original_archive_sha_with_different_units_cannot_confirm_a_lost_reply() {
    committed_day(true).await;
}

async fn committed_day(replaced: bool) {
    use metrilark_ops::restore::cp_failover::MaintenanceJob;
    use metrilark_ops::restore::cp_restore::ledger::archive_load::ArchiveLoader;
    let database = Database::new().await;
    let db = &database.admin;
    let req = populated_hours(db).await;
    super::super::execute(db, "DELETE FROM public.usage_open").await;
    let writer = login(db, "ledger_writer").await;
    let restore = login(db, "cp_restore").await;
    let audit = login(db, "cp_failover").await;
    let cp = Failover::new(audit.clone());
    ordinary_seal(&writer, req.from_hour + Duration::hours(1)).await;
    let seal = recovery_seal(&writer).await.unwrap();
    let (op, journal) = operation(&seal);
    let files = Files::new(&op);
    let store = files.store();
    let source = inputs(&files, &op, &seal);
    let pre = BeforeArchive::check(&op, &seal, &journal, &[], &source, id(77)).unwrap();
    let list = ArchivePlan {
        days: vec![super::super::archived_day_for(id(7), id(9))],
        totals: BTreeMap::from([(id(7), 5)]),
    };
    let plan = Some(&list);
    cp.pause_for_restore("restore_test").await.unwrap();
    let run = cp.pin_gap(&store, &op, &pre, plan).await.unwrap();
    let mut loader = CpArchiveLoader::new(restore.clone());
    // Simulate process loss after SQL committed, before the step audit.
    let mut supplied = list.days[0].clone();
    if replaced {
        supplied.usage[0]["units"] = serde_json::json!(6);
    }
    let day = loader.load(&supplied).await.unwrap();
    assert_eq!((day.inserted, day.skipped), (1, 0));
    let reopened = cp.resume_gap(&files.store(), &op).await.unwrap();
    if replaced {
        assert!(
            reopened
                .load(&files.store(), plan, &mut loader)
                .await
                .is_err()
        );
        assert_eq!(count(db,"SELECT count(*) FROM operator_event WHERE details->'result'->'stage'->>'kind'='loaded'").await,0);
        return;
    }
    reopened
        .load(&files.store(), plan, &mut loader)
        .await
        .unwrap();
    run.load(&store, plan, &mut loader).await.unwrap();
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM operator_event WHERE details->>'helper'='ledger_archive_load'"
        )
        .await,
        1
    );
    assert_eq!(count(db,"SELECT count(*) FROM operator_event WHERE details->'result'->'stage'->>'inserted'='1' AND details->'result'->'stage'->>'skipped'='0'").await,1);
    assert!(
        !cp.pause(MaintenanceJob::All, "already_paused")
            .await
            .unwrap()
    );
    let other = login(db, "cp_failover").await;
    let other_cp = Failover::new(other.clone());
    let archive_peer = login(db, "cp_restore").await;
    super::super::execute(&archive_peer, "SET lock_timeout='150ms'").await;
    let mut parallel = CpArchiveLoader::new(archive_peer.clone());
    let refused=run.capture(&store,|_|async {
        // A separate connection must be unable to release ALL while a
        // capture owns the four rows. Use a database lock timeout.
        super::super::execute(&other,"SET lock_timeout='150ms'").await;
        assert!(other_cp.resume(MaintenanceJob::All).await.is_err());
        assert!(parallel.load(&list.days[0]).await.is_err());
        assert_eq!(count(db,"SELECT count(*) FROM maintenance_pause WHERE job IN ('all','reports','billing_write','billing_timers')").await,4);
        Err(seed::Closed::Session)
    }).await;
    assert_eq!(refused.unwrap_err().0, "restore_gap_evidence_unavailable");
    assert!(other_cp.resume(MaintenanceJob::All).await.unwrap());
    assert!(
        other_cp
            .pause(MaintenanceJob::All, "another_pause")
            .await
            .unwrap()
    );
    assert!(cp.resume_gap(&store, &op).await.is_err());
    assert!(run.load(&store, plan, &mut loader).await.is_err());
    assert!(cp.pin_gap(&store, &op, &pre, plan).await.is_err());
    archive_peer.close().await;
    other.close().await;
    writer.close().await;
    restore.close().await;
    audit.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn archive_work_after_pause_but_before_the_first_pin_cannot_be_hidden() {
    use metrilark_ops::restore::cp_restore::ledger::archive_load::ArchiveLoader;
    let database = Database::new().await;
    let db = &database.admin;
    let req = populated_hours(db).await;
    super::super::execute(db, "DELETE FROM public.usage_open").await;
    let writer = login(db, "ledger_writer").await;
    let restore = login(db, "cp_restore").await;
    let audit = login(db, "cp_failover").await;
    let cp = Failover::new(audit.clone());
    cp.pause_for_restore("restore_test").await.unwrap();
    ordinary_seal(&writer, req.from_hour + Duration::hours(1)).await;
    let seal = recovery_seal(&writer).await.unwrap();
    let (op, journal) = operation(&seal);
    let files = Files::new(&op);
    let store = files.store();
    let source = inputs(&files, &op, &seal);
    let pre = BeforeArchive::check(&op, &seal, &journal, &[], &source, id(77)).unwrap();
    let list = ArchivePlan {
        days: vec![super::super::archived_day()],
        totals: BTreeMap::from([(id(0xdead), 5)]),
    };
    let mut loader = CpArchiveLoader::new(restore.clone());
    let committed = loader
        .load(&super::super::archived_day_for(id(7), id(9)))
        .await
        .unwrap();
    assert_eq!(committed.inserted, 1);
    assert!(cp.pin_gap(&store, &op, &pre, Some(&list)).await.is_err());
    assert!(cp.pin_gap(&store, &op, &pre, None).await.is_err());
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM operator_event WHERE details->>'step'='9'"
        )
        .await,
        0
    );
    assert!(!files.slot.join("prearchive.body").exists());
    restore.close().await;
    audit.close().await;
    writer.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn empty_gap_plan_needs_a_complete_audit_even_after_a_lost_reply() {
    checkpoint(false, true).await;
}
