use super::*;
use chrono::{TimeZone, Utc};
use metrilark_processing::RestorePositionError;
use uuid::Uuid;

fn origin(n: u128) -> RestoreOrigin {
    RestoreOrigin {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(n),
    }
}

fn plan(kind: PositionKind, position: Option<(u64, i64)>, accepted: bool) -> UncleanRollbackPlan {
    let at = Utc
        .with_ymd_and_hms(2026, 12, 1, 10, 0, 0)
        .single()
        .expect("time");
    UncleanRollbackPlan {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(2),
        stream: "journal".into(),
        journal_epoch: 2,
        position_kind: kind,
        journal_txid: position.map(|p| p.0),
        journal_seq: position.map(|p| p.1),
        accepted_at: accepted.then_some(at),
        processed_until: at,
        written_at: at,
    }
}

fn cut(certified: (u64, i64), suffix: &[(u64, i64)]) -> FrozenCutView {
    FrozenCutView {
        parent: origin(2),
        child: origin(3),
        certified: JournalPos::new(certified.0, certified.1),
        suffix: suffix.iter().map(|p| JournalPos::new(p.0, p.1)).collect(),
    }
}

fn ledger(position: (u64, i64)) -> ConsumerCursor {
    ConsumerCursor {
        origin: origin(2),
        position: Some(JournalPos::new(position.0, position.1)),
        accepted_at_present: true,
    }
}

#[test]
fn restore_checkpoint_cursor_follows_position_kind() {
    let known = consumer_cursor(&plan(PositionKind::Known, Some((90, 90)), true)).expect("known");
    assert_eq!(known.position, Some(JournalPos::new(90, 90)));
    assert!(known.accepted_at_present);
    let bottom =
        consumer_cursor(&plan(PositionKind::BootstrapBottom, None, false)).expect("bottom");
    assert_eq!(bottom.position, None);
    let missing = consumer_cursor(&plan(PositionKind::RestoredMissing, Some((90, 90)), false))
        .expect("restored missing");
    assert!(
        !missing.accepted_at_present,
        "first cycle without time pruning"
    );
    assert!(consumer_cursor(&plan(PositionKind::Known, None, true)).is_err());
}

#[test]
fn restore_checkpoint_normalizes_each_side_before_min() {
    // C = 100, S = {110}: CH at 120 rebases to 110, not clamped to C;
    // the ledger at 105 rebases to C; the worker starts at the smaller.
    let start = worker_start(
        &plan(PositionKind::Known, Some((120, 120)), true),
        &ledger((105, 105)),
        &cut((100, 100), &[(110, 110)]),
    )
    .expect("normalized");
    assert_eq!(start.clickhouse.position, Some(JournalPos::new(110, 110)));
    assert_eq!(start.ledger.position, Some(JournalPos::new(100, 100)));
    assert_eq!(start.worker, Some(JournalPos::new(100, 100)));
    // p ≤ C is kept as is.
    let kept = worker_start(
        &plan(PositionKind::Known, Some((90, 90)), true),
        &ledger((105, 105)),
        &cut((100, 100), &[(110, 110)]),
    )
    .expect("kept");
    assert_eq!(kept.worker, Some(JournalPos::new(90, 90)));
}

#[test]
fn restore_checkpoint_foreign_origin_is_closed() {
    let mut foreign = plan(PositionKind::Known, Some((90, 90)), true);
    foreign.activation_id = Uuid::from_u128(7);
    let refused = worker_start(&foreign, &ledger((90, 90)), &cut((100, 100), &[]));
    assert!(matches!(
        refused,
        Err(ChRestoreError::Position(RestorePositionError::OriginClosed))
    ));
}
