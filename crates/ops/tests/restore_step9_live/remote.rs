//! Exercise step 9 with the host file checks behind callbacks. Only the
//! journal and transport are fixtures. The worker and audit use separate
//! PostgreSQL logins. Both dispatch paths must replay the same corrections.
use super::*;
use metrilark_ops::{
    host::recovery::{Amendments, Frozen, Measured},
    restore::{
        cp_failover::{Failover, ledger_gap::GapStart},
        cp_restore::ledger::archive_load::{ArchivePlan, CpArchiveLoader},
    },
};
use std::{collections::BTreeMap, future::ready};

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn remote_replays_a_lost_capture_reply_without_an_archive() {
    replay(false).await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn remote_replays_a_lost_capture_reply_after_archive_load() {
    replay(true).await;
}

async fn checkpoints(db: &PgPool) -> i64 {
    count(
        db,
        "SELECT count(*) FROM operator_event WHERE action='restore.run' AND details->>'step'='9'",
    )
    .await
}

async fn no_corrections(db: &PgPool) {
    for sql in [
        "SELECT count(*) FROM ledger_restore_gap_operation",
        "SELECT count(*) FROM usage_adjustment WHERE reason='restore_gap'",
        "SELECT count(*) FROM operator_event WHERE details->>'helper'='ledger_restore_gap'",
    ] {
        assert_eq!(count(db, sql).await, 0, "{sql}");
    }
}

async fn set_correction_count(db: &PgPool, previous: i64, replacement: i64) {
    let result = sqlx::query(
        "UPDATE operator_event SET details=jsonb_set(details,'{result,stage,corrections,count}',to_jsonb($2::bigint),false)
         WHERE action='restore.run' AND details->>'step'='9'
         AND details#>>'{result,stage,kind}'='captured'
         AND details#>'{result,stage,corrections,count}'=to_jsonb($1::bigint)",
    )
    .bind(previous)
    .bind(replacement)
    .execute(db)
    .await
    .unwrap();
    assert_eq!(result.rows_affected(), 1);
}

async fn replay(archive: bool) {
    let database = Database::new().await;
    let db = &database.admin;
    let req = populated_hours(db).await;
    let writer = login(db, "ledger_writer").await;
    let restore = login(db, "cp_restore").await;
    let audit = login(db, "cp_failover").await;
    let cp = Failover::new(audit.clone());
    ordinary_seal(&writer, req.from_hour + Duration::hours(1)).await;
    let seal = recovery_seal(&writer).await.unwrap();
    let (op, journal) = operation(&seal);
    let list = ArchivePlan {
        days: vec![super::super::archived_day()],
        totals: BTreeMap::from([(id(0xdead), 5)]),
    };
    let plan = archive.then_some(&list);
    let wrong = (!archive).then_some(&list);
    assert!(cp.begin_gap(&op, &journal, plan).await.is_err());
    cp.pause_for_restore("restore_test").await.unwrap();
    assert!(cp.select_gap(&op, None, plan).await.is_err());
    let opening = cp.begin_gap(&op, &journal, plan).await.unwrap();
    let GapStart::Capture(first) = cp.select_gap(&op, Some(&journal), plan).await.unwrap() else {
        unreachable!()
    };
    assert_eq!(opening.exposure_id(), first.exposure_id());
    let files = Files::new(&op);
    let store = files.store();
    store.pin_source_intent(&op, opening.exposure_id()).unwrap();
    let held = inputs(&files, &op, &seal);
    let pre =
        BeforeArchive::check(&op, &seal, &journal, &[], &held, opening.exposure_id()).unwrap();
    let source = pre.freeze(&store).unwrap();
    let frozen = Frozen::reopen(&store, &op, source).unwrap();

    // A real, internally consistent reply for another operation must not
    // authorize this one, even when the host reuses the requested exposure id.
    let mut other = op.clone();
    other.operation_id = id(401);
    let second = Files::new(&other);
    let foreign = second.store();
    foreign
        .pin_source_intent(&other, opening.exposure_id())
        .unwrap();
    let held = inputs(&second, &other, &seal);
    let alternate =
        BeforeArchive::check(&other, &seal, &journal, &[], &held, opening.exposure_id()).unwrap();
    let another = alternate.freeze(&foreign).unwrap();
    let foreign_reply = || Frozen::reopen(&foreign, &other, another);
    assert!(
        cp.pin_frozen(&opening, &foreign_reply().unwrap(), plan)
            .await
            .is_err()
    );
    assert!(cp.pin_frozen(&opening, &frozen, wrong).await.is_err());
    assert_eq!(checkpoints(db).await, 0);
    let run = cp.pin_frozen(&opening, &frozen, plan).await.unwrap();
    cp.pin_frozen(&opening, &frozen, plan).await.unwrap();
    assert!(cp.select_gap(&op, None, wrong).await.is_err());
    let mut changed = journal.clone();
    changed.h0_positions = Some([0; 32]);
    assert!(cp.select_gap(&op, Some(&changed), plan).await.is_err());
    assert!(cp.begin_gap(&op, &journal, plan).await.is_err());
    assert!(matches!(
        cp.select_gap(&op, Some(&journal), plan).await.unwrap(),
        GapStart::Resume(_)
    ));
    assert_eq!(checkpoints(db).await, 1);

    let reopen = |pin| {
        assert_eq!(pin, source);
        ready(Frozen::reopen(&store, &op, pin))
    };
    let mut loader = CpArchiveLoader::new(restore.clone());
    assert!(
        cp.resume_gap_with(&op, |_| ready(foreign_reply()))
            .await
            .is_err()
    );
    assert!(run.load_with(wrong, &mut loader, reopen).await.is_err());
    assert!(
        run.load_with(plan, &mut loader, |_| ready(foreign_reply()))
            .await
            .is_err()
    );
    let body = files.slot.join("prearchive.body");
    let hidden = files.slot.join("missing");
    fs::rename(&body, &hidden).unwrap();
    assert!(cp.resume_gap_with(&op, reopen).await.is_err());
    assert!(run.load_with(plan, &mut loader, reopen).await.is_err());
    fs::rename(&hidden, &body).unwrap();
    assert_eq!(checkpoints(db).await, 1);
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM ledger_gap WHERE actor='ledger_archive_load'"
        )
        .await,
        0
    );

    run.load_with(plan, &mut loader, reopen).await.unwrap();
    let resumed = cp.resume_gap_with(&op, reopen).await.unwrap();
    resumed.load_with(plan, &mut loader, reopen).await.unwrap();
    let status = cp.gap_status(op.operation_id).await.unwrap();
    assert_eq!((status.stage, status.archive_planned), ("loaded", archive));
    assert_eq!(
        (status.inserted, status.skipped),
        (Some(0), Some(i64::from(archive)))
    );
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM ledger_gap WHERE actor='ledger_archive_load'"
        )
        .await,
        i64::from(archive)
    );

    // Save the worker body but lose the reply before CP can pin it.
    let mut captured = None;
    let mut loaded = None;
    let (slot, operation, pool, storage) = (&files, &op, &writer, &store);
    let (reply, archive_reply) = (&mut captured, &mut loaded);
    let lost = resumed
        .capture_with(|pin, archive_pin, expected| async move {
            assert_eq!(pin, source);
            assert!(expected.is_none());
            assert_eq!(archive_pin.is_some(), archive);
            let (original, seal) = BeforeArchive::resume(storage, operation, pin).unwrap();
            let pass = original.after_archive(storage, pin, archive_pin).unwrap();
            let bytes = worker(pool, &pass, &seal, true).await;
            *reply = Some(slot.save(
                operation,
                ArtifactKind::SeedGapActuals,
                operation.source.cp_cursor,
                &bytes,
            ));
            *archive_reply = archive_pin;
            Err(seed::Closed::Session)
        })
        .await;
    assert!(lost.is_err());
    let receipt = captured.unwrap();
    writer.close().await;
    assert_eq!(checkpoints(db).await, 2);
    let mut sink = CpGapWriter::new(restore.clone());
    assert!(run.apply(&store, &mut sink).await.is_err());
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_restore_gap_operation").await,
        0
    );

    let GapStart::Resume(retry) = cp.select_gap(&op, None, plan).await.unwrap() else {
        unreachable!()
    };
    retry.load_with(plan, &mut loader, reopen).await.unwrap();
    retry
        .capture_with(|pin, archive_pin, expected| {
            assert_eq!((pin, archive_pin), (source, loaded));
            assert!(expected.is_none());
            ready(Measured::reopen(&store, &op, pin, archive_pin, None))
        })
        .await
        .unwrap();
    let check = |pin, archive_pin, expected: Option<seed::Receipt>| {
        assert_eq!((pin, archive_pin), (source, loaded));
        assert_eq!(expected.as_ref(), Some(&receipt));
        ready(Measured::reopen(
            &store,
            &op,
            pin,
            archive_pin,
            expected.as_ref(),
        ))
    };
    let amendments = |pin, archive_pin, expected: seed::Receipt| {
        assert_eq!((pin, archive_pin), (source, loaded));
        assert_eq!(expected, receipt);
        ready(Amendments::reopen(&store, &op, pin, archive_pin, &expected))
    };
    // Failure after the host read but before its reply cannot start dispatch.
    let mut read = false;
    let failed = retry
        .apply_with(&mut sink, |pin, archive_pin, expected| {
            assert_eq!((pin, archive_pin), (source, loaded));
            assert_eq!(expected, receipt);
            Amendments::reopen(&store, &op, pin, archive_pin, &expected).unwrap();
            read = true;
            ready(Err(seed::Closed::Session))
        })
        .await;
    assert!(read && failed.is_err());
    no_corrections(db).await;
    assert_eq!(checkpoints(db).await, 3);

    let body = files.slot.join("seed_gap_actuals.body");
    let original = fs::read(&body).unwrap();
    let mut altered = original.clone();
    altered[0] ^= 1;
    fs::write(&body, altered).unwrap();
    assert!(retry.capture_with(check).await.is_err());
    assert!(retry.apply_with(&mut sink, amendments).await.is_err());
    assert!(retry.apply(&store, &mut sink).await.is_err());
    no_corrections(db).await;
    assert_eq!(checkpoints(db).await, 3);
    fs::write(&body, original).unwrap();

    // The host body and receipt are intact. Neither dispatch path may
    // ignore the independent correction count in the captured event.
    set_correction_count(db, 2, 3).await;
    assert!(retry.apply_with(&mut sink, amendments).await.is_err());
    assert!(retry.apply(&store, &mut sink).await.is_err());
    no_corrections(db).await;
    assert_eq!(checkpoints(db).await, 3);
    set_correction_count(db, 3, 2).await;
    retry.capture_with(check).await.unwrap();
    let ids = retry.apply_with(&mut sink, amendments).await.unwrap();
    assert_eq!(ids.len(), 2);
    let final_run = cp.resume_gap_with(&op, reopen).await.unwrap();
    final_run.capture_with(check).await.unwrap();
    assert_eq!(final_run.apply(&store, &mut sink).await.unwrap(), ids);
    assert_eq!(
        final_run.apply_with(&mut sink, amendments).await.unwrap(),
        ids
    );
    let status = cp.gap_status(op.operation_id).await.unwrap();
    assert_eq!((status.stage, status.adjustments), ("applied", Some(2)));

    cp.pause_for_restore("second_restore").await.unwrap();
    assert!(cp.resume_gap_with(&op, reopen).await.is_err());
    assert!(
        final_run
            .load_with(plan, &mut loader, reopen)
            .await
            .is_err()
    );
    assert!(final_run.capture_with(check).await.is_err());
    assert!(final_run.apply_with(&mut sink, amendments).await.is_err());
    assert!(final_run.apply(&store, &mut sink).await.is_err());
    assert_eq!(checkpoints(db).await, 4);
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_restore_gap_operation").await,
        2
    );
    restore.close().await;
    audit.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn remote_pause_changed_while_the_host_was_freezing() {
    let database = Database::new().await;
    let db = &database.admin;
    let req = populated_hours(db).await;
    let writer = login(db, "ledger_writer").await;
    let audit = login(db, "cp_failover").await;
    let cp = Failover::new(audit.clone());
    ordinary_seal(&writer, req.from_hour + Duration::hours(1)).await;
    let seal = recovery_seal(&writer).await.unwrap();
    let (op, journal) = operation(&seal);
    cp.pause_for_restore("restore_test").await.unwrap();
    let opening = cp.begin_gap(&op, &journal, None).await.unwrap();
    let files = Files::new(&op);
    let store = files.store();
    store.pin_source_intent(&op, opening.exposure_id()).unwrap();
    let held = inputs(&files, &op, &seal);
    let pre =
        BeforeArchive::check(&op, &seal, &journal, &[], &held, opening.exposure_id()).unwrap();
    let source = pre.freeze(&store).unwrap();
    let frozen = Frozen::reopen(&store, &op, source).unwrap();
    cp.pause_for_restore("second_restore").await.unwrap();
    assert!(cp.pin_frozen(&opening, &frozen, None).await.is_err());
    let next = cp.begin_gap(&op, &journal, None).await.unwrap();
    assert_ne!(next.exposure_id(), opening.exposure_id());
    assert!(cp.pin_frozen(&next, &frozen, None).await.is_err());
    assert_eq!(checkpoints(db).await, 0);
    no_corrections(db).await;
    writer.close().await;
    audit.close().await;
}

#[path = "process.rs"]
mod process;
