//! Destructive to the dedicated, disposable journal fixture. The input
//! reservation is bound to the fixture dataset, operation and receipt.
use super::*;
use metrilark_ops::fencing::evidence::{Certificate, CertificateKind};
use metrilark_ops::restore::core::allocator::{ControlPlaneReadback, Reserved};
use metrilark_ops::restore::core::rebase::LedgerReadback;

#[tokio::test]
#[ignore = "requires a disposable journal initialized by reservation.sql"]
async fn step8_rechecks_the_pending_lineage_and_readback_before_publish() {
    let journal = Journal::open().await;
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT current_database()::text")
            .fetch_one(&journal.admin)
            .await
            .unwrap(),
        "metrilark_readback_fixture"
    );
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(db).await;
    cursor_at(db, PARENT, 150).await;
    let original = cursor(db).await;
    let mut altered = request(55, [0xab; 32]);
    let request = request(55, [0xab; 32]);
    let proof = include_bytes!("reservation.ndjson").as_slice();
    let reserved = Reserved {
        dataset: Uuid::from_u128(DATASET),
        generation: 2,
        activation: Uuid::from_u128(CHILD),
        operation: request.operation_id,
    };
    let certificate = Certificate {
        kind: CertificateKind::MonotoneProcessed,
        receipt_id: Uuid::from_u128(0xa1),
        receipt_sha256: [0xab; 32],
        coverage_id: Uuid::from_u128(0xc1),
        coverage_sha256: [0xff; 32],
        coverage_bytes: u64::try_from(proof.len()).unwrap(),
        coverage_rows: 1,
        closed_h: Some("91".into()),
        surviving_txid: Some("90".into()),
        surviving_seq: Some(90),
    };
    use sha2::{Digest, Sha256};
    let build = |cert, req, lsn, bytes: &[u8]| {
        LedgerReadback::from_proof(
            &failover,
            &journal.failover,
            req,
            cert,
            Utc::now(),
            lsn,
            bytes,
        )
    };
    assert!(build(&certificate, &request, 0x3060, proof).is_err());
    let certificate = Certificate {
        coverage_sha256: Sha256::digest(proof).into(),
        ..certificate.clone()
    };
    assert!(build(&certificate, &request, 0x3061, proof).is_err());
    assert!(build(&certificate, &request, 0x3060, &proof[..proof.len() - 1]).is_err());
    let mut view = request.cut.cut().clone();
    view.suffix = vec![JournalPos::new(140, 140)];
    altered.cut = VerifiedCut::verify(
        view,
        SuffixCoverage::Complete,
        ProofCapture::Complete {
            body_bytes: certificate.coverage_bytes,
            rows: 1,
        },
    )
    .unwrap();
    assert!(build(&certificate, &altered, 0x3060, proof).is_err());
    let mut reader = build(&certificate, &request, 0x3060, proof).unwrap();
    let mut foreign = reserved.clone();
    foreign.operation = Uuid::new_v4();
    assert!(!reader.verified(&foreign).await.unwrap());
    assert_eq!(cursor(db).await, original);
    assert!(reader.verified(&reserved).await.unwrap());
    assert!(reader.verified(&reserved).await.unwrap());
    assert_eq!(
        count(db, "SELECT count(*) FROM public.ledger_rebase_operation").await,
        1
    );
    assert_eq!(
        journal.position().await,
        format!("{},2,110,110", Uuid::from_u128(CHILD))
    );
    assert_eq!(journal.history_rows().await, 0);
    journal.close().await;
    failover.close().await;
}
