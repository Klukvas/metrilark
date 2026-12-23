use super::*;
use chrono::TimeZone;
use metrilark_processing::RestorePositionError;
use uuid::Uuid;

fn origin() -> RestoreOrigin {
    RestoreOrigin {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(2),
    }
}

fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0)
        .single()
        .expect("time")
}

fn pos(txid: u64, seq: i64) -> JournalPos {
    JournalPos::new(txid, seq)
}

fn plan(kind: PositionKind, position: Option<(u64, i64)>) -> UncleanRollbackPlan {
    UncleanRollbackPlan {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(2),
        stream: "journal".into(),
        journal_epoch: 1,
        position_kind: kind,
        journal_txid: position.map(|p| p.0),
        journal_seq: position.map(|p| p.1),
        accepted_at: (kind == PositionKind::Known).then(at),
        processed_until: at(),
        written_at: at(),
    }
}

fn known(position: (u64, i64)) -> UncleanRollbackPlan {
    plan(PositionKind::Known, Some(position))
}

fn facts(cursor: Option<(u64, i64)>, highwater: Option<(u64, i64)>) -> JournalFacts {
    JournalFacts {
        origin: origin(),
        epoch: 1,
        cursor_origin: origin(),
        cursor_epoch: 1,
        cursor_position: cursor.map(|p| pos(p.0, p.1)),
        cursor_closed_h: cursor.map(|_| 300),
        cursor_processed_until: cursor.map(|_| at()),
        highwater_position: highwater.map(|p| pos(p.0, p.1)),
        highwater_closed_h: highwater.map(|_| 310),
    }
}

fn ledger(position: Option<(u64, i64)>) -> ConsumerCursor {
    ConsumerCursor {
        origin: origin(),
        position: position.map(|p| pos(p.0, p.1)),
        accepted_at_present: false,
    }
}

fn written(rollback: Rollback) -> CursorTarget {
    match rollback {
        Rollback::Write(target) => target,
        other => panic!("expected a write, got {other:?}"),
    }
}

#[test]
fn restore_rollback_writes_the_checkpoint_with_its_certificate() {
    let rollback = plan_rollback(
        &known((90, 90)),
        &ledger(Some((95, 95))),
        &facts(Some((200, 200)), Some((200, 200))),
    )
    .expect("planned");
    let target = written(rollback);
    assert_eq!(target.position, Some(pos(90, 90)));
    assert_eq!(target.certificate, Certificate::Processed { closed_h: 300 });
    assert_eq!(target.timestamp_state, TimestampState::Known);
    assert_eq!(target.accepted_at, Some(at()));
    assert_eq!(target.processed_until, Some(at()));
    assert_eq!(target.epoch, 1);
}

#[test]
fn restore_rollback_takes_the_ledger_when_it_is_lower_and_claims_no_time() {
    let target = written(
        plan_rollback(
            &known((90, 90)),
            &ledger(Some((80, 80))),
            &facts(Some((200, 200)), Some((200, 200))),
        )
        .expect("planned"),
    );
    assert_eq!(target.position, Some(pos(80, 80)));
    // Neither the checkpoint's accepted_at nor its watermark belong to 80.
    assert_eq!(target.timestamp_state, TimestampState::RestoredMissing);
    assert_eq!(target.accepted_at, None);
    assert_eq!(target.processed_until, None);
}

#[test]
fn restore_rollback_clamps_a_checkpoint_above_the_highwater() {
    let target = written(
        plan_rollback(
            &known((250, 250)),
            &ledger(Some((260, 260))),
            &facts(Some((300, 300)), Some((200, 200))),
        )
        .expect("planned"),
    );
    assert_eq!(target.position, Some(pos(200, 200)));
    assert_eq!(target.timestamp_state, TimestampState::RestoredMissing);
    assert_eq!(target.processed_until, None);
}

#[test]
fn restore_rollback_never_lifts_the_cursor() {
    let at_target = plan_rollback(
        &known((90, 90)),
        &ledger(Some((95, 95))),
        &facts(Some((90, 90)), Some((200, 200))),
    );
    assert_eq!(
        at_target.expect("kept"),
        Rollback::Keep(KeepReason::AtTarget)
    );
    let below = plan_rollback(
        &known((90, 90)),
        &ledger(Some((95, 95))),
        &facts(Some((50, 50)), Some((200, 200))),
    );
    assert_eq!(
        below.expect("kept"),
        Rollback::Keep(KeepReason::BelowTarget)
    );
    let bottom = plan_rollback(
        &known((90, 90)),
        &ledger(Some((95, 95))),
        &facts(None, Some((200, 200))),
    );
    assert_eq!(
        bottom.expect("kept"),
        Rollback::Keep(KeepReason::BelowTarget)
    );
}

#[test]
fn restore_rollback_rerun_finds_its_own_work_done() {
    let first = written(
        plan_rollback(
            &known((90, 90)),
            &ledger(Some((95, 95))),
            &facts(Some((200, 200)), Some((200, 200))),
        )
        .expect("planned"),
    );
    // The row after the first run: the target's own position.
    let after = facts(Some((90, 90)), Some((200, 200)));
    assert_eq!(first.position, after.cursor_position);
    let again = plan_rollback(&known((90, 90)), &ledger(Some((95, 95))), &after);
    assert_eq!(again.expect("kept"), Rollback::Keep(KeepReason::AtTarget));
}

#[test]
fn restore_rollback_bottom_needs_epoch_one() {
    let bottom_plan = plan(PositionKind::BootstrapBottom, None);
    let target = written(
        plan_rollback(
            &bottom_plan,
            &ledger(None),
            &facts(Some((200, 200)), Some((200, 200))),
        )
        .expect("epoch one"),
    );
    assert_eq!(target.position, None);
    assert_eq!(target.certificate, Certificate::Bootstrap);
    assert_eq!(target.timestamp_state, TimestampState::Bottom);
    assert_eq!(target.processed_until, None);

    let mut later = facts(Some((200, 200)), Some((200, 200)));
    later.epoch = 2;
    later.cursor_epoch = 2;
    let mut later_plan = bottom_plan;
    later_plan.journal_epoch = 2;
    let refused = plan_rollback(&later_plan, &ledger(None), &later);
    assert!(matches!(
        refused,
        Err(ChRestoreError::Refused("cursor_certificate_unavailable"))
    ));
}

#[test]
fn restore_rollback_needs_a_closed_horizon_for_a_processed_certificate() {
    let mut without = facts(Some((200, 200)), Some((200, 200)));
    without.cursor_closed_h = None;
    // The highwater's horizon stands in for a restore-floor cursor's.
    let target = written(
        plan_rollback(&known((90, 90)), &ledger(Some((95, 95))), &without).expect("planned"),
    );
    assert_eq!(target.certificate, Certificate::Processed { closed_h: 310 });
    without.highwater_closed_h = None;
    let refused = plan_rollback(&known((90, 90)), &ledger(Some((95, 95))), &without);
    assert!(matches!(
        refused,
        Err(ChRestoreError::Refused("cursor_certificate_unavailable"))
    ));
}

#[test]
fn restore_rollback_of_a_forked_journal_is_refused_without_a_cut() {
    let mut forked = facts(Some((200, 200)), Some((200, 200)));
    forked.origin.activation_id = Uuid::from_u128(9);
    forked.cursor_origin = forked.origin;
    assert_eq!(lineage(&known((90, 90)), &forked), Lineage::Forked);
    let refused = plan_rollback(&known((90, 90)), &ledger(Some((95, 95))), &forked);
    assert!(matches!(
        refused,
        Err(ChRestoreError::Refused("restore_cut_unavailable"))
    ));

    let mut epoch = facts(Some((200, 200)), Some((200, 200)));
    epoch.epoch = 2;
    epoch.cursor_epoch = 2;
    assert_eq!(lineage(&known((90, 90)), &epoch), Lineage::Forked);

    let mut stray_cursor = facts(Some((200, 200)), Some((200, 200)));
    stray_cursor.cursor_epoch = 2;
    assert_eq!(lineage(&known((90, 90)), &stray_cursor), Lineage::Forked);
}

#[test]
fn restore_rollback_foreign_ledger_origin_is_closed() {
    let mut foreign = ledger(Some((95, 95)));
    foreign.origin.activation_id = Uuid::from_u128(7);
    let refused = plan_rollback(
        &known((90, 90)),
        &foreign,
        &facts(Some((200, 200)), Some((200, 200))),
    );
    assert!(matches!(
        refused,
        Err(ChRestoreError::Position(RestorePositionError::OriginClosed))
    ));
}

#[test]
fn restore_rollback_without_a_highwater_only_keeps_a_bottom_cursor() {
    let bottom_plan = plan(PositionKind::BootstrapBottom, None);
    let kept = plan_rollback(&bottom_plan, &ledger(None), &facts(None, None));
    assert_eq!(kept.expect("kept"), Rollback::Keep(KeepReason::AtTarget));
    let refused = plan_rollback(
        &known((90, 90)),
        &ledger(Some((95, 95))),
        &facts(None, None),
    );
    assert!(matches!(
        refused,
        Err(ChRestoreError::Refused("cursor_highwater_bottom"))
    ));
}

#[test]
fn restore_ledger_consumer_reads_the_control_plane_cursor() {
    let consumer = ledger_consumer(origin(), Some(95), Some(7)).expect("position");
    assert_eq!(consumer.position, Some(pos(95, 7)));
    assert_eq!(
        ledger_consumer(origin(), None, None)
            .expect("bottom")
            .position,
        None
    );
    for (txid, seq) in [(Some(-1), Some(1)), (Some(1), None), (None, Some(1))] {
        assert!(matches!(
            ledger_consumer(origin(), txid, seq),
            Err(ChRestoreError::Refused("ledger_cursor_out_of_range"))
        ));
    }
}

#[test]
fn restore_certificate_names_match_the_cursor_check() {
    assert_eq!(Certificate::Bootstrap.kind(), "bootstrap");
    assert_eq!(Certificate::Bootstrap.closed_h(), None);
    let processed = Certificate::Processed { closed_h: 5 };
    assert_eq!(
        (processed.kind(), processed.closed_h()),
        ("processed", Some(5))
    );
    assert_eq!(TimestampState::RestoredMissing.as_str(), "restored_missing");
}

#[test]
fn restore_rollback_refuses_only_after_a_complete_before_replay() {
    assert!(matches!(
        refuse_after_replay(true),
        Err(ChRestoreError::Refused("replay_already_done"))
    ));
    assert_eq!(refuse_after_replay(false).ok(), Some(()));
}

#[test]
fn restore_rollback_first_run_ignores_the_live_watermark() {
    // The journal is not restored: the worker ran up to step 1, so its
    // watermark is already past the restore's start on the first run.
    let started_at = at() + chrono::Duration::hours(1);
    let mut live = facts(Some((200, 200)), Some((200, 200)));
    live.cursor_processed_until = Some(started_at + chrono::Duration::minutes(5));
    assert_eq!(refuse_after_replay(false).ok(), Some(()));
    let first = plan_rollback(&known((90, 90)), &ledger(Some((95, 95))), &live);
    assert!(matches!(first, Ok(Rollback::Write(_))), "{first:?}");
}

#[test]
fn restore_rollback_rerun_after_its_own_write_is_not_a_replay() {
    let target = written(
        plan_rollback(
            &known((90, 90)),
            &ledger(Some((95, 95))),
            &facts(Some((200, 200)), Some((200, 200))),
        )
        .expect("planned"),
    );
    // The row a crash right after the write leaves behind: no complete
    // before_replay row, so the rerun goes on and finds its own write.
    let mut after = facts(Some((90, 90)), Some((200, 200)));
    after.cursor_processed_until = target.processed_until;
    assert_eq!(refuse_after_replay(false).ok(), Some(()));
    let again = plan_rollback(&known((90, 90)), &ledger(Some((95, 95))), &after);
    assert_eq!(again.expect("kept"), Rollback::Keep(KeepReason::AtTarget));
}

#[test]
fn restore_rollback_checks_ledger_lineage_even_at_bootstrap() {
    let mut foreign = ledger(None);
    foreign.origin.dataset_id = Uuid::from_u128(12);
    let refused = plan_rollback(
        &plan(PositionKind::BootstrapBottom, None),
        &foreign,
        &facts(None, None),
    );
    assert!(matches!(
        refused,
        Err(ChRestoreError::Position(RestorePositionError::OriginClosed))
    ));
}
