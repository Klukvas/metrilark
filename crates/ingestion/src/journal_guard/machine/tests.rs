//! Exact thresholds of the mode machine: one tick before, exactly at, one after.
use super::{Action, EntryCause, Machine, Mode, Observation};
use crate::journal_guard::timings::GuardTimings;
use std::time::Duration;
use tokio::time::Instant;

const TICK: Duration = Duration::from_secs(1);

fn healthy(at: Instant) -> Observation {
    Observation {
        at,
        sync_streaming: true,
        sync_flush: Some(100),
        syncrep_stalled: false,
        return_ready: true,
    }
}

fn lost(at: Instant) -> Observation {
    Observation {
        at,
        sync_streaming: false,
        sync_flush: None,
        syncrep_stalled: false,
        return_ready: false,
    }
}

/// Degraded mode: the standby streams asynchronously (parameter empty).
fn ready(at: Instant) -> Observation {
    Observation {
        sync_streaming: false,
        sync_flush: None,
        ..healthy(at)
    }
}

fn synchronous(allow: bool) -> Machine {
    Machine::new(GuardTimings::PRODUCTION, allow, Mode::Synchronous, None)
}

#[test]
fn entry_exactly_ten_seconds_after_the_first_loss() {
    let start = Instant::now();
    let mut machine = synchronous(true);
    assert_eq!(machine.step(healthy(start)), Action::Wait);
    let lost_at = start + TICK;
    for second in 0..10 {
        let action = machine.step(lost(lost_at + TICK * second));
        assert_eq!(action, Action::Wait, "{second} s after the loss");
    }
    let action = machine.step(lost(lost_at + TICK * 10));
    assert_eq!(
        action,
        Action::Enter {
            cause: EntryCause::NoSyncStandby,
            from_lsn: Some(100)
        },
        "exactly 10 s"
    );
    // Not confirmed (the action failed): decided again one tick later.
    assert!(matches!(
        machine.step(lost(lost_at + TICK * 11)),
        Action::Enter { .. }
    ));
}

#[test]
fn a_healthy_tick_restarts_the_entry_streak() {
    let start = Instant::now();
    let mut machine = synchronous(true);
    for second in 0..9 {
        machine.step(lost(start + TICK * second));
    }
    machine.step(healthy(start + TICK * 9));
    for second in 10..20 {
        assert_eq!(machine.step(lost(start + TICK * second)), Action::Wait);
    }
    assert!(matches!(
        machine.step(lost(start + TICK * 20)),
        Action::Enter { .. }
    ));
}

#[test]
fn a_long_syncrep_wait_enters_at_once_and_unknown_flush_stays_null() {
    let start = Instant::now();
    let mut machine = synchronous(true);
    let stalled = Observation {
        syncrep_stalled: true,
        sync_flush: None,
        ..healthy(start)
    };
    assert_eq!(
        machine.step(stalled),
        Action::Enter {
            cause: EntryCause::SyncRepWait,
            from_lsn: None
        }
    );
}

#[test]
fn from_lsn_is_the_highest_observed_sync_flush() {
    let start = Instant::now();
    let mut machine = synchronous(true);
    machine.step(Observation {
        sync_flush: Some(300),
        ..healthy(start)
    });
    machine.step(Observation {
        sync_flush: Some(200),
        ..healthy(start + TICK)
    });
    for second in 2..12 {
        machine.step(lost(start + TICK * second));
    }
    assert_eq!(
        machine.step(lost(start + TICK * 12)),
        Action::Enter {
            cause: EntryCause::NoSyncStandby,
            from_lsn: Some(300)
        }
    );
}

#[test]
fn allow_degraded_off_reports_once_and_never_enters() {
    let start = Instant::now();
    let mut machine = synchronous(false);
    for second in 0..10 {
        assert_eq!(machine.step(lost(start + TICK * second)), Action::Wait);
    }
    assert_eq!(
        machine.step(lost(start + TICK * 10)),
        Action::Refuse {
            cause: EntryCause::NoSyncStandby
        }
    );
    for second in 11..100 {
        assert_eq!(machine.step(lost(start + TICK * second)), Action::Wait);
    }
    assert_eq!(machine.mode(), Mode::Synchronous);
}

fn degraded_at(entered: Instant) -> Machine {
    Machine::new(
        GuardTimings::PRODUCTION,
        true,
        Mode::Degraded,
        Some(entered),
    )
}

#[test]
fn return_needs_sixty_seconds_of_streaming_exactly() {
    let entered = Instant::now();
    let mut machine = degraded_at(entered);
    let first = entered + Duration::from_secs(600);
    for second in 0..60 {
        assert_eq!(machine.step(ready(first + TICK * second)), Action::Wait);
    }
    assert_eq!(machine.step(ready(first + TICK * 60)), Action::StartReturn);
}

#[test]
fn lag_of_sixteen_mebibytes_or_a_gap_restarts_the_return_streak() {
    let entered = Instant::now();
    let mut machine = degraded_at(entered);
    let first = entered + Duration::from_secs(600);
    for second in 0..59 {
        machine.step(ready(first + TICK * second));
    }
    // return_ready is false at lag >= 16 MiB (SQL `lag < 16 MiB`).
    machine.step(lost(first + TICK * 59));
    for second in 60..120 {
        assert_eq!(machine.step(ready(first + TICK * second)), Action::Wait);
    }
    assert_eq!(machine.step(ready(first + TICK * 120)), Action::StartReturn);
}

#[test]
fn return_no_earlier_than_five_minutes_after_the_entry() {
    let entered = Instant::now();
    let mut machine = degraded_at(entered);
    // Streaming from the entry on: the streak is long enough at 60 s, the
    // spacing holds the return until exactly 300 s.
    for second in 0..300 {
        assert_eq!(
            machine.step(ready(entered + TICK * second)),
            Action::Wait,
            "{second} s"
        );
    }
    assert_eq!(
        machine.step(ready(entered + TICK * 300)),
        Action::StartReturn
    );
}

#[test]
fn return_samples_to_lsn_then_closes_when_flushed() {
    let start = Instant::now();
    let mut machine = degraded_at(start);
    machine.confirm(Action::StartReturn, start);
    // Restored parameter not yet effective: the standby is not sync yet.
    assert_eq!(machine.step(ready(start + TICK)), Action::Wait);
    let sync = |at, flush| Observation {
        sync_flush: Some(flush),
        ..healthy(at)
    };
    assert_eq!(
        machine.step(sync(start + TICK * 2, 50)),
        Action::SampleReturnLsn
    );
    machine.sampled(500);
    assert_eq!(machine.step(sync(start + TICK * 3, 499)), Action::Wait);
    let close = machine.step(sync(start + TICK * 4, 500));
    assert_eq!(
        close,
        Action::CloseReturn {
            to_lsn: 500,
            caught_up_lsn: 500
        }
    );
    machine.confirm(close, start + TICK * 4);
    assert_eq!(machine.mode(), Mode::Synchronous);
}

#[test]
fn standby_lost_while_returning_reverts_without_a_new_row() {
    let start = Instant::now();
    let mut machine = degraded_at(start);
    machine.confirm(Action::StartReturn, start);
    for second in 1..11 {
        assert_eq!(machine.step(lost(start + TICK * second)), Action::Wait);
    }
    let abort = machine.step(lost(start + TICK * 11));
    assert_eq!(
        abort,
        Action::AbortReturn {
            cause: EntryCause::NoSyncStandby
        }
    );
    machine.confirm(abort, start + TICK * 11);
    assert_eq!(machine.mode(), Mode::Degraded);
    // The abort counts as an entry: the next return waits 5 min again.
    let after = start + TICK * 11;
    for second in 1..300 {
        assert_eq!(machine.step(ready(after + TICK * second)), Action::Wait);
    }
    assert_eq!(machine.step(ready(after + TICK * 300)), Action::StartReturn);
}

#[test]
fn entry_is_not_delayed_by_the_return_spacing() {
    let start = Instant::now();
    let mut machine = degraded_at(start);
    machine.confirm(Action::StartReturn, start);
    machine.step(Observation {
        sync_flush: Some(10),
        ..healthy(start + TICK)
    });
    machine.sampled(10);
    let close = machine.step(Observation {
        sync_flush: Some(10),
        ..healthy(start + TICK * 2)
    });
    machine.confirm(close, start + TICK * 2);
    let lost_at = start + TICK * 3;
    for second in 0..10 {
        machine.step(lost(lost_at + TICK * second));
    }
    assert!(matches!(
        machine.step(lost(lost_at + TICK * 10)),
        Action::Enter { .. }
    ));
}

#[test]
fn a_slow_sync_standby_with_degradation_forbidden_is_reported_once() {
    let start = Instant::now();
    let mut machine = synchronous(false);
    let slow = |at| Observation {
        syncrep_stalled: true,
        ..healthy(at)
    };
    assert_eq!(
        machine.step(slow(start)),
        Action::Refuse {
            cause: EntryCause::SyncRepWait
        }
    );
    for second in 1..30 {
        assert_eq!(machine.step(slow(start + TICK * second)), Action::Wait);
    }
    // Healthy without a stalled wait ends the episode; the next one reports again.
    assert_eq!(machine.step(healthy(start + TICK * 30)), Action::Wait);
    assert!(matches!(
        machine.step(slow(start + TICK * 31)),
        Action::Refuse { .. }
    ));
}
