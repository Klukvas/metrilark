//! The external archive receipt is a fixture. The seal, post-archive
//! snapshot and wire body are read through the real ledger_writer login.
use super::*;
use seed::sink_actor::gap::ReceiptRef;

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn advanced_seal_requires_the_same_archive_receipt_on_capture_and_replay() {
    let database = Database::new().await;
    let db = &database.admin;
    let req = populated_hours(db).await;
    let writer = login(db, "ledger_writer").await;
    ordinary_seal(&writer, req.from_hour + Duration::hours(1)).await;
    let seal = recovery_seal(&writer).await.unwrap();
    let (op, journal) = operation(&seal);
    let files = Files::new(&op);
    let held = inputs(&files, &op, &seal);
    let pre = BeforeArchive::check(&op, &seal, &journal, &[], &held, id(77)).unwrap();
    let expected = pre.freeze(&files.store()).unwrap();

    super::super::execute(
        db,
        "UPDATE public.ledger_cursor SET sealed_until='2026-01-01 12:00:00+00'",
    )
    .await;
    let advanced = recovery_seal(&writer).await.unwrap();
    assert_eq!(
        advanced.sealed_until,
        seal.sealed_until + Duration::hours(1)
    );
    assert_eq!(advanced.cursor, seal.cursor);
    assert_eq!(advanced.certificate_id, seal.certificate_id);

    // Refuse the changed seal before emitting even the first worker frame.
    let missing = pre.after_archive(&files.store(), expected, None).unwrap();
    worker(&writer, &missing, &seal, false).await;
    worker(&writer, &missing, &advanced, false).await;

    let archive = ReceiptRef {
        id: id(78),
        sha256: [0xa7; 32],
    };
    let resume = |receipt| {
        let (reopened, original) = BeforeArchive::resume(&files.store(), &op, expected).unwrap();
        assert_eq!(original, seal);
        reopened
            .after_archive(&files.store(), expected, receipt)
            .unwrap()
    };
    let pass = resume(Some(archive));
    let bytes = worker(&writer, &pass, &seal, true).await;
    writer.close().await;
    let pin = files.save(
        &op,
        ArtifactKind::SeedGapActuals,
        op.source.cp_cursor,
        &bytes,
    );

    // The pinned worker body binds both components of the archive receipt.
    // Neither a retry nor a conflict may call the worker a second time.
    for replacement in [
        None,
        Some(ReceiptRef {
            id: id(79),
            ..archive
        }),
        Some(ReceiptRef {
            sha256: [0xb7; 32],
            ..archive
        }),
    ] {
        let changed = resume(replacement);
        assert!(
            changed
                .capture(&files.store(), |_| async { panic!("relaunched worker") })
                .await
                .is_err()
        );
    }
    let retry = resume(Some(archive));
    assert_eq!(
        retry
            .capture(&files.store(), |_| async { panic!("relaunched worker") })
            .await
            .unwrap(),
        pin
    );
}
