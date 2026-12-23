use super::*;
use crate::journal_lifecycle::schedule;

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("time")
        .with_timezone(&Utc)
}

const T: LifecycleTimings = LifecycleTimings::PRODUCTION;

fn hour() -> DateTime<Utc> {
    at("2026-11-13T08:00:00Z")
}

fn captured(c: DateTime<Utc>, recorded: Recorded) -> Option<(Deadlines, Recorded)> {
    Some((
        Deadlines::new(c, [c + Span::minutes(11), c + Span::minutes(22)], &T),
        recorded,
    ))
}

fn view(
    now: DateTime<Utc>,
    captured: Option<(Deadlines, Recorded)>,
    leaves: [LeafState; 2],
) -> View {
    View {
        now,
        event_hour: hour(),
        due: schedule::due(hour()),
        privacy: schedule::privacy_deadline(hour(), schedule::EVENT_WINDOW_H),
        paused: false,
        captured,
        leaves,
        round_overrun: false,
    }
}

#[test]
fn healthy_round_order() {
    let c = schedule::due(hour()) + Span::seconds(10);
    let a = LeafState::Attached;
    let d = LeafState::Detached;
    let g = LeafState::Gone;
    assert_eq!(next(&view(c, None, [a, a]), &T), Step::Capture);
    let r = Recorded::default();
    assert_eq!(next(&view(c, captured(c, r), [a, a]), &T), Step::Detach(0));
    assert_eq!(next(&view(c, captured(c, r), [d, a]), &T), Step::Detach(1));
    assert_eq!(
        next(&view(c, captured(c, r), [LeafState::Pending, a]), &T),
        Step::Finalize(0)
    );
    assert_eq!(
        next(&view(c, captured(c, r), [d, d]), &T),
        Step::PreDropCheck
    );
    let checked = Recorded {
        pre_drop: Some(true),
        ..r
    };
    assert_eq!(next(&view(c, captured(c, checked), [d, d]), &T), Step::Drop);
    // Unknown COMMIT or restart after DROP: the catalog decides.
    assert_eq!(
        next(&view(c, captured(c, checked), [g, g]), &T),
        Step::RecordDropCommitted
    );
    let dropped = Recorded {
        drop_committed: true,
        ..checked
    };
    assert_eq!(
        next(&view(c, captured(c, dropped), [g, g]), &T),
        Step::PrimaryReadback
    );
    let primary = Recorded {
        primary: Some(true),
        ..dropped
    };
    assert_eq!(
        next(&view(c, captured(c, primary), [g, g]), &T),
        Step::StandbyReadback
    );
    let standby = Recorded {
        standby: Some(true),
        ..primary
    };
    assert_eq!(
        next(&view(c, captured(c, standby), [g, g]), &T),
        Step::Complete
    );
    let incident = Recorded {
        incident: true,
        ..standby
    };
    assert_eq!(
        next(&view(c, captured(c, incident), [g, g]), &T),
        Step::Done
    );
    let complete = Recorded {
        complete: true,
        ..standby
    };
    assert_eq!(
        next(&view(c, captured(c, complete), [g, g]), &T),
        Step::Done
    );
}

#[test]
fn no_destructive_step_after_a_failure_or_spent_window() {
    let c = schedule::due(hour()) + Span::seconds(10);
    let a = LeafState::Attached;
    let d = LeafState::Detached;
    let failed = Recorded {
        pre_drop: Some(false),
        ..Recorded::default()
    };
    assert_eq!(
        next(&view(c, captured(c, failed), [d, d]), &T),
        Step::Stop(Stop::PreDropFailed)
    );
    assert_eq!(
        next(&view(c, None, [a, d]), &T),
        Step::Stop(Stop::LeavesNotAttached)
    );
    assert_eq!(
        next(
            &view(c, captured(c, Recorded::default()), [LeafState::Gone, d]),
            &T
        ),
        Step::Stop(Stop::InconsistentLeaves)
    );
    // The event window ends at C+11 min exactly: no new lease after a restart.
    let r = Recorded::default();
    assert_eq!(
        next(
            &view(
                c + Span::minutes(11) - Span::microseconds(1),
                captured(c, r),
                [a, a]
            ),
            &T
        ),
        Step::Detach(0)
    );
    assert_eq!(
        next(&view(c + Span::minutes(11), captured(c, r), [a, a]), &T),
        Step::Stop(Stop::DetachBudget)
    );
    assert_eq!(
        next(
            &view(
                c + Span::minutes(11),
                captured(c, r),
                [LeafState::Pending, a]
            ),
            &T
        ),
        Step::Stop(Stop::DetachBudget)
    );
    assert_eq!(
        next(
            &view(
                c + Span::minutes(22),
                captured(c, r),
                [d, LeafState::Pending]
            ),
            &T
        ),
        Step::Stop(Stop::DetachBudget)
    );
}

#[test]
fn pause_never_detaches_or_drops_but_after_drop_readbacks_continue() {
    let c = schedule::due(hour()) + Span::seconds(10);
    let a = LeafState::Attached;
    let mut paused = view(c, None, [a, a]);
    paused.paused = true;
    assert_eq!(next(&paused, &T), Step::Paused);
    paused.captured = captured(c, Recorded::default());
    assert_eq!(next(&paused, &T), Step::Paused);
    paused.captured = captured(
        c,
        Recorded {
            drop_committed: true,
            ..Recorded::default()
        },
    );
    paused.leaves = [LeafState::Gone; 2];
    assert_eq!(next(&paused, &T), Step::PrimaryReadback);
}

#[test]
fn missed_bounds_at_their_exact_limits() {
    let due = schedule::due(hour());
    let a = LeafState::Attached;
    // Not captured yet: dispatch 1 min after due, then the privacy deadline.
    assert_eq!(
        missed(&view(due + Span::minutes(1), None, [a, a]), &T),
        None
    );
    assert_eq!(
        missed(
            &view(due + Span::minutes(1) + Span::microseconds(1), None, [a, a]),
            &T
        ),
        Some(Missed::DispatchLate)
    );
    let privacy = hour() + Span::hours(98);
    assert_eq!(
        missed(&view(privacy + Span::microseconds(1), None, [a, a]), &T),
        Some(Missed::PrivacyDeadline)
    );
    // Captured in time; the round ends at C+25 min, the standby at C+26 min.
    let c = due + Span::seconds(30);
    let r = Recorded::default();
    assert_eq!(
        missed(&view(c + Span::minutes(25), captured(c, r), [a, a]), &T),
        None
    );
    assert_eq!(
        missed(
            &view(
                c + Span::minutes(25) + Span::microseconds(1),
                captured(c, r),
                [a, a]
            ),
            &T
        ),
        Some(Missed::RoundBudget)
    );
    let primary = Recorded {
        drop_committed: true,
        primary: Some(true),
        ..r
    };
    assert_eq!(
        missed(
            &view(c + Span::minutes(26), captured(c, primary), [a, a]),
            &T
        ),
        None
    );
    assert_eq!(
        missed(
            &view(
                c + Span::minutes(26) + Span::microseconds(1),
                captured(c, primary),
                [a, a]
            ),
            &T
        ),
        Some(Missed::StandbyBudget)
    );
    let late = due + Span::minutes(1) + Span::microseconds(1);
    assert_eq!(
        missed(&view(late, captured(late, r), [a, a]), &T),
        Some(Missed::DispatchLate)
    );
    let mut overrun = view(c + Span::minutes(2), captured(c, primary), [a, a]);
    overrun.round_overrun = true;
    assert_eq!(missed(&overrun, &T), Some(Missed::RoundBudget));
}

/// Every combination of recorded phases (3 x 2 x 3 x 3 x 2 x 2 = 216),
/// decoded from one index: digits base 3 for the three results, then bits.
fn every_recorded() -> Vec<Recorded> {
    let results = [None, Some(true), Some(false)];
    (0..216usize)
        .map(|code| Recorded {
            pre_drop: results[code % 3],
            primary: results[code / 3 % 3],
            standby: results[code / 9 % 3],
            drop_committed: code / 27 % 2 == 1,
            incident: code / 54 % 2 == 1,
            complete: code / 108 % 2 == 1,
        })
        .collect()
}

/// 2-31: "waits only for the standby" is a machine position: after the DROP
/// is recorded the next step is the standby readback, and nothing else.
#[test]
fn awaiting_only_the_standby_is_a_position_of_the_recorded_phases() {
    let c = schedule::due(hour()) + Span::seconds(10);
    let gone = [LeafState::Gone; 2];
    let all = every_recorded();
    assert_eq!(all.len(), 216);
    let mut waiting = 0;
    for recorded in all {
        let expected = recorded.drop_committed
            && recorded.primary.is_some()
            && recorded.standby.is_none()
            && !recorded.complete;
        assert_eq!(recorded.awaits_standby_only(), expected, "{recorded:?}");
        if recorded.drop_committed && !recorded.complete {
            let step = next(&view(c, captured(c, recorded), gone), &T);
            assert_eq!(
                step == Step::StandbyReadback,
                expected,
                "{recorded:?} {step:?}"
            );
        }
        waiting += usize::from(expected);
    }
    // drop_committed, primary pass/fail, no standby, not complete; any pre-DROP
    // result and incident flag: 3 x 2 x 2.
    assert_eq!(waiting, 12);
}

/// 2-33: a restart takes up every round a drive can still step: with a
/// standby record exactly the rounds whose next step is `complete` (a crash
/// between the standby record and `complete`), never a completed round or a
/// failed pre-DROP check that already holds its incident.
#[test]
fn a_restart_resumes_the_rounds_with_a_step_left() {
    let c = schedule::due(hour()) + Span::seconds(10);
    let gone = [LeafState::Gone; 2];
    for recorded in every_recorded() {
        if recorded.complete {
            assert!(!recorded.resumable(), "{recorded:?}");
        } else if recorded.drop_committed && recorded.standby.is_some() {
            let step = next(&view(c, captured(c, recorded), gone), &T);
            assert_eq!(
                recorded.resumable(),
                step == Step::Complete,
                "{recorded:?} {step:?}"
            );
        } else if recorded.standby.is_none() {
            let stopped = recorded.incident && recorded.pre_drop == Some(false);
            assert_eq!(recorded.resumable(), !stopped, "{recorded:?}");
        }
    }
    let between = Recorded {
        pre_drop: Some(true),
        drop_committed: true,
        primary: Some(true),
        standby: Some(true),
        incident: false,
        complete: false,
    };
    assert!(between.resumable());
}
