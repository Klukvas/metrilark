use chrono::{Duration, TimeZone};
use uuid::Uuid;

use super::recorder::Recorded;
use super::*;
use crate::alerts::{record_epoch_mismatch, record_late, record_window_close_missing};
use crate::journal::JournalReadError;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 19, 12, 0, 0).unwrap()
}

fn other_failure() -> Result<CycleOutcome, CycleError> {
    Err(CycleError::Journal(JournalReadError::PartialNull))
}

const STAMP: &str = "ledger_cycle_last_success_timestamp_seconds";

fn at(position: i64) -> Option<Position> {
    Some(Position {
        txid: 1,
        seq: position,
    })
}

fn minutes(n: i64) -> Duration {
    Duration::minutes(n)
}

#[test]
fn caught_up_reads_zero_even_with_an_old_head() {
    let mut tracker = BehindTracker::default();
    assert_eq!(
        tracker.observe(true, at(5), Some(now() - minutes(90)), now()),
        0.0
    );
}

#[test]
fn falling_behind_reads_the_age_of_the_newest_applied_event_not_of_the_head() {
    let mut tracker = BehindTracker::default();
    // Journal head is fresh; the batch just applied is 40 min old and more waits.
    let lag = tracker.observe(false, at(10), Some(now() - minutes(40)), now());
    assert_eq!(lag, 2400.0);
    let later = tracker.observe(false, at(20), Some(now() - minutes(39)), now() + minutes(1));
    assert_eq!(later, 2400.0);
}

#[test]
fn stuck_on_a_gap_grows_from_first_sight() {
    let mut tracker = BehindTracker::default();
    assert_eq!(tracker.observe(false, at(7), None, now()), 0.0);
    assert_eq!(
        tracker.observe(false, at(7), None, now() + minutes(20)),
        1200.0
    );
    assert_eq!(
        tracker.observe(false, at(7), None, now() + minutes(90)),
        5400.0
    );
}

#[test]
fn an_advancing_cursor_restarts_a_gap_count() {
    let mut tracker = BehindTracker::default();
    tracker.observe(false, at(7), None, now());
    assert_eq!(
        tracker.observe(false, at(8), None, now() + minutes(30)),
        0.0
    );
    assert_eq!(
        tracker.observe(false, at(8), None, now() + minutes(40)),
        600.0
    );
}

#[test]
fn catching_up_returns_to_zero_and_forgets_the_gap() {
    let mut tracker = BehindTracker::default();
    tracker.observe(false, at(7), None, now());
    assert_eq!(tracker.observe(true, at(9), None, now() + minutes(30)), 0.0);
    assert_eq!(
        tracker.observe(false, at(9), None, now() + minutes(31)),
        0.0
    );
}

#[test]
fn a_restart_counts_from_a_readable_event_else_from_the_start() {
    let mut with_event = BehindTracker::default();
    assert_eq!(
        with_event.observe(false, at(3), Some(now() - minutes(50)), now()),
        3000.0
    );
    let mut gap = BehindTracker::default();
    assert_eq!(gap.observe(false, at(3), None, now()), 0.0);
}

#[test]
fn a_clock_behind_the_event_clamps_to_zero() {
    let mut tracker = BehindTracker::default();
    assert_eq!(
        tracker.observe(false, at(1), Some(now() + minutes(1)), now()),
        0.0
    );
}

#[test]
fn the_published_gauge_follows_the_tracker() {
    let recorded = Recorded::default();
    let lag = recorded.run(|| observe_lag(false, at(99), Some(now() - minutes(20)), now()));
    assert_eq!(lag, 1200.0);
    assert_eq!(recorded.gauge("ledger_lag_seconds", &[]), Some(1200.0));
    recorded.run(|| observe_lag(true, at(100), None, now()));
    assert_eq!(recorded.gauge("ledger_lag_seconds", &[]), Some(0.0));
}

#[test]
fn start_publishes_every_cycle_series_with_the_stamp_at_start_time() {
    let recorded = Recorded::default();
    recorded.run(|| init_ledger(now()));
    assert_eq!(recorded.gauge(STAMP, &[]), Some(now().timestamp() as f64));
    for reason in ["epoch_mismatch", "cursor_missing"] {
        assert_eq!(
            recorded.gauge("ledger_stopped", &[("reason", reason)]),
            Some(0.0)
        );
    }
    assert_eq!(recorded.counter("ledger_late_events_total", &[]), Some(0.0));
    assert_eq!(
        recorded.gauge("ledger_lag_seconds", &[]),
        None,
        "lag is not guessed at start"
    );
}

#[test]
fn start_publishes_every_reconcile_and_expire_series_at_zero() {
    let recorded = Recorded::default();
    recorded.run(|| {
        init_reconcile();
        init_expire(now());
    });
    for side in ["hourly", "ch"] {
        assert_eq!(
            recorded.counter("ledger_reconcile_breaches_total", &[("side", side)]),
            Some(0.0)
        );
    }
    assert_eq!(
        recorded.counter("quota_window_close_missing_total", &[]),
        Some(0.0)
    );
    for part in [
        "expire_call",
        "expire_check",
        "expire_horizon",
        "reconcile_pass",
    ] {
        assert_eq!(
            recorded.counter("ledger_observe_failures_total", &[("part", part)]),
            Some(0.0)
        );
    }
    assert_eq!(recorded.gauge("ledger_expire_overdue", &[]), Some(0.0));
    assert_eq!(
        recorded.gauge("ledger_expire_check_last_success_timestamp_seconds", &[]),
        Some(now().timestamp() as f64)
    );
    assert_eq!(
        recorded.gauge("ledger_reconcile_last_success_timestamp_seconds", &[]),
        None,
        "unset until a pass has really run"
    );
}

#[test]
fn a_finished_reconcile_pass_stamps_its_gauge() {
    let recorded = Recorded::default();
    recorded.run(|| reconcile_pass_succeeded(now() + Duration::days(1)));
    assert_eq!(
        recorded.gauge("ledger_reconcile_last_success_timestamp_seconds", &[]),
        Some((now() + Duration::days(1)).timestamp() as f64)
    );
}

#[test]
fn a_successful_cycle_stamps_and_clears_both_stops() {
    let recorded = Recorded::default();
    recorded.run(|| {
        set_stopped(StopReason::EpochMismatch, true);
        set_stopped(StopReason::CursorMissing, true);
        cycle_finished(&Ok(CycleOutcome::Idle), now());
    });
    assert_eq!(recorded.gauge(STAMP, &[]), Some(now().timestamp() as f64));
    for reason in ["epoch_mismatch", "cursor_missing"] {
        assert_eq!(
            recorded.gauge("ledger_stopped", &[("reason", reason)]),
            Some(0.0)
        );
    }
}

#[test]
fn an_epoch_mismatch_raises_its_stop_without_stamping() {
    let recorded = Recorded::default();
    recorded.run(|| cycle_finished(&Err(CycleError::EpochMismatch), now()));
    assert_eq!(
        recorded.gauge("ledger_stopped", &[("reason", "epoch_mismatch")]),
        Some(1.0)
    );
    assert_eq!(recorded.gauge(STAMP, &[]), None);
}

#[test]
fn a_missing_cursor_raises_its_stop_only() {
    let recorded = Recorded::default();
    recorded.run(|| {
        cycle_finished(&Err(CycleError::Cp(CpError::MissingCursor)), now());
    });
    assert_eq!(
        recorded.gauge("ledger_stopped", &[("reason", "cursor_missing")]),
        Some(1.0)
    );
    assert_eq!(
        recorded.gauge("ledger_stopped", &[("reason", "epoch_mismatch")]),
        None
    );
}

#[test]
fn any_other_failure_changes_no_series() {
    let recorded = Recorded::default();
    recorded.run(|| {
        cycle_finished(&Ok(CycleOutcome::Applied), now());
        set_stopped(StopReason::EpochMismatch, true);
        cycle_finished(&other_failure(), now() + Duration::hours(1));
    });
    assert_eq!(recorded.gauge(STAMP, &[]), Some(now().timestamp() as f64));
    assert_eq!(
        recorded.gauge("ledger_stopped", &[("reason", "epoch_mismatch")]),
        Some(1.0)
    );
}

#[test]
fn the_record_functions_publish_their_series() {
    let recorded = Recorded::default();
    recorded.run(|| {
        record_late(Uuid::from_u128(1), now(), "production", "billable");
        record_late(Uuid::from_u128(2), now(), "staging", "billable");
        record_window_close_missing(Uuid::from_u128(1), now(), now());
        record_epoch_mismatch(1, 2);
    });
    assert_eq!(recorded.counter("ledger_late_events_total", &[]), Some(2.0));
    assert_eq!(
        recorded.counter("quota_window_close_missing_total", &[]),
        Some(1.0)
    );
    assert_eq!(
        recorded.gauge("ledger_stopped", &[("reason", "epoch_mismatch")]),
        Some(1.0)
    );
}

#[test]
fn breaches_are_counted_per_side() {
    let recorded = Recorded::default();
    recorded.run(|| {
        count_breaches(BreachSide::Hourly, 3);
        count_breaches(BreachSide::Ch, 2);
        count_breaches(BreachSide::Hourly, 1);
    });
    assert_eq!(
        recorded.counter("ledger_reconcile_breaches_total", &[("side", "hourly")]),
        Some(4.0)
    );
    assert_eq!(
        recorded.counter("ledger_reconcile_breaches_total", &[("side", "ch")]),
        Some(2.0)
    );
}

#[test]
fn a_clear_expire_step_stamps_and_publishes_zero() {
    let recorded = Recorded::default();
    recorded.run(|| expire_step_finished(true, OverdueCheck::Clear, now()));
    assert_eq!(recorded.gauge("ledger_expire_overdue", &[]), Some(0.0));
    assert_eq!(
        recorded.gauge("ledger_expire_check_last_success_timestamp_seconds", &[]),
        Some(now().timestamp() as f64)
    );
}

#[test]
fn an_overdue_expire_step_publishes_one() {
    let recorded = Recorded::default();
    recorded.run(|| expire_step_finished(true, OverdueCheck::Overdue, now()));
    assert_eq!(recorded.gauge("ledger_expire_overdue", &[]), Some(1.0));
}

#[test]
fn a_failed_check_keeps_the_gauge_and_the_stamp_and_is_counted() {
    let recorded = Recorded::default();
    recorded.run(|| {
        expire_step_finished(true, OverdueCheck::Overdue, now());
        expire_step_finished(
            true,
            OverdueCheck::Failed(FailedPart::ExpireCheck),
            now() + Duration::days(1),
        );
    });
    assert_eq!(recorded.gauge("ledger_expire_overdue", &[]), Some(1.0));
    assert_eq!(
        recorded.gauge("ledger_expire_check_last_success_timestamp_seconds", &[]),
        Some(now().timestamp() as f64)
    );
    assert_eq!(
        recorded.counter("ledger_observe_failures_total", &[("part", "expire_check")]),
        Some(1.0)
    );
}

#[test]
fn a_failed_call_still_publishes_the_check_but_does_not_stamp() {
    let recorded = Recorded::default();
    recorded.run(|| expire_step_finished(false, OverdueCheck::Clear, now()));
    assert_eq!(recorded.gauge("ledger_expire_overdue", &[]), Some(0.0));
    assert_eq!(
        recorded.gauge("ledger_expire_check_last_success_timestamp_seconds", &[]),
        None
    );
    assert_eq!(
        recorded.counter("ledger_observe_failures_total", &[("part", "expire_call")]),
        Some(1.0)
    );
}

#[test]
fn an_unreadable_horizon_is_counted_under_its_own_part() {
    let recorded = Recorded::default();
    recorded
        .run(|| expire_step_finished(true, OverdueCheck::Failed(FailedPart::ExpireHorizon), now()));
    assert_eq!(
        recorded.counter(
            "ledger_observe_failures_total",
            &[("part", "expire_horizon")]
        ),
        Some(1.0)
    );
    assert_eq!(recorded.gauge("ledger_expire_overdue", &[]), None);
}

#[test]
fn no_series_carries_an_organisation_project_or_user_label() {
    let recorded = Recorded::default();
    recorded.run(|| {
        init_ledger(now());
        init_reconcile();
        init_expire(now());
        record_late(Uuid::from_u128(1), now(), "production", "billable");
        count_failure(FailedPart::ReconcilePass);
    });
    assert_eq!(recorded.label_keys(), ["part", "reason", "side"]);
}
