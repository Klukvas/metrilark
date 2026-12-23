//! 4-07 S12: the restore entrypoint refuses a bare restore floor before it
//! touches any database (`restore_floor_requires_processed_ancestry` cannot
//! be skipped on the way to `ledger_set_epoch`).

use metrilark_metering::restore_position::{
    FrozenCutView, JournalPos, ProofCapture, RestoreOrigin, RestorePositionError, SuffixCoverage,
    VerifiedCut,
};
use metrilark_ops::restore::core::rebase::{LedgerRebase, RebaseError, rebase_ledger};
use metrilark_ops::restore::cp_failover::Failover;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

fn origin(activation: u128) -> RestoreOrigin {
    RestoreOrigin {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(activation),
    }
}

#[tokio::test]
async fn restore_floor_requires_processed_ancestry_before_any_database_call() {
    let cut = FrozenCutView {
        parent: origin(1),
        child: origin(2),
        certified: JournalPos::new(90, 90),
        suffix: vec![JournalPos::new(110, 110)],
    };
    let proof = ProofCapture::Complete {
        body_bytes: 64,
        rows: 1,
    };
    let request = LedgerRebase {
        operation_id: Uuid::from_u128(7),
        cut: VerifiedCut::verify(cut, SuffixCoverage::Complete, proof).expect("cut"),
        ancestry: None,
        target_epoch: 2,
    };
    // A pool that cannot connect: the refusal has to come first.
    let pool = PgPoolOptions::new()
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .expect("lazy pool");
    let refused = rebase_ledger(&Failover::new(pool), &request).await;
    assert_eq!(
        refused,
        Err(RebaseError::Position(
            RestorePositionError::RestoreFloorNotCertificate
        ))
    );
}
