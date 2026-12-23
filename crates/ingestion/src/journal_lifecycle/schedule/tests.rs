use super::*;

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("time")
        .with_timezone(&Utc)
}

const US: Span = Span::microseconds(1);

#[test]
fn healthy_arithmetic_93_below_120() {
    assert_eq!(healthy_bound_minutes(), 93);
    assert!(healthy_bound_minutes() < PRIVACY_MIN);
    assert_eq!(PRIVACY_MIN - healthy_bound_minutes(), 27);
    let t = at("2026-11-13T08:00:00Z");
    // event: 97h33m < 98h; business: 169h33m < 170h.
    assert_eq!(
        healthy_bound(t, EVENT_WINDOW_H) - t,
        Span::hours(97) + Span::minutes(33)
    );
    assert_eq!(
        healthy_bound(t, BUSINESS_WINDOW_H) - t,
        Span::hours(169) + Span::minutes(33)
    );
    assert!(healthy_bound(t, EVENT_WINDOW_H) < privacy_deadline(t, EVENT_WINDOW_H));
    assert_eq!(privacy_deadline(t, EVENT_WINDOW_H) - t, Span::hours(98));
    assert_eq!(privacy_deadline(t, BUSINESS_WINDOW_H) - t, Span::hours(170));
}

#[test]
fn due_is_exactly_t_plus_1h_w_5min_at_the_microsecond() {
    let t = at("2026-11-13T08:00:00Z");
    let due = due(t);
    assert_eq!(due, at("2026-11-17T09:05:00Z"));
    assert!(!is_due(due - US, t));
    assert!(is_due(due, t));
    assert!(is_due(due + US, t));
    // Both leaves of one round are due together.
    let b = business_hour(t);
    assert_eq!(
        b + Span::hours(1) + Span::hours(BUSINESS_WINDOW_H) + Span::minutes(5),
        due
    );
}

#[test]
fn read_threshold_is_the_lookup_reach_of_the_leaf() {
    let t = at("2026-11-13T08:00:00Z");
    let threshold = read_threshold(t);
    // A lookup at R reads [R-W, R+1h): R = threshold - 1us reaches the last microsecond of the leaf.
    let last_reader = threshold - US;
    assert!(last_reader - Span::hours(EVENT_WINDOW_H) < t + Span::hours(1));
    // R = threshold: lower bound t+1h, the leaf is outside the window.
    assert_eq!(threshold - Span::hours(EVENT_WINDOW_H), t + Span::hours(1));
    assert_eq!(due(t) - threshold, Span::minutes(5));
}

#[test]
fn dispatch_bound_one_minute_after_due() {
    let t = at("2026-11-13T08:00:00Z");
    let timings = LifecycleTimings::PRODUCTION;
    let limit = due(t) + Span::minutes(1);
    assert!(!dispatch_late(limit - US, t, &timings));
    assert!(!dispatch_late(limit, t, &timings));
    assert!(dispatch_late(limit + US, t, &timings));
}

#[test]
fn deadlines_are_absolute_and_detach_timeouts_never_renew() {
    let timings = LifecycleTimings::PRODUCTION;
    let c = at("2026-11-17T09:05:30Z");
    let manifest = [c + Span::minutes(11), c + Span::minutes(22)];
    let d = Deadlines::new(c, manifest, &timings);
    assert_eq!(d.round_end, c + Span::minutes(25));
    assert_eq!(d.standby_end, c + Span::minutes(26));
    assert_eq!(
        d.detach_timeout(0, c, &timings),
        Some(std::time::Duration::from_secs(660))
    );
    // After 8 min of waiting and a restart only 3 min of the window remain.
    assert_eq!(
        d.detach_timeout(0, c + Span::minutes(8), &timings),
        Some(std::time::Duration::from_secs(180))
    );
    assert_eq!(
        d.detach_timeout(0, manifest[0] - US, &timings),
        Some(std::time::Duration::from_micros(1))
    );
    assert_eq!(d.detach_timeout(0, manifest[0], &timings), None);
    assert_eq!(d.detach_timeout(0, manifest[0] + US, &timings), None);
    // The business window starts after the event one: at most 11 min, ends at C+22.
    assert_eq!(
        d.detach_timeout(1, c + Span::minutes(1), &timings),
        Some(std::time::Duration::from_secs(660))
    );
    assert_eq!(
        d.detach_timeout(1, c + Span::minutes(20), &timings),
        Some(std::time::Duration::from_secs(120))
    );
}

#[test]
fn operation_ids_are_deterministic_per_dataset_and_hour() {
    let dataset = Uuid::from_u128(7);
    let t = at("2026-11-13T08:00:00Z");
    assert_eq!(operation_id(dataset, t), operation_id(dataset, t));
    assert_ne!(
        operation_id(dataset, t),
        operation_id(dataset, t + Span::hours(1))
    );
    assert_ne!(
        operation_id(dataset, t),
        operation_id(Uuid::from_u128(8), t)
    );
    assert_eq!(operation_id(dataset, t).get_version_num(), 8);
    assert_eq!(floor_hour(at("2026-11-13T08:59:59.999999Z")), t);
    assert_eq!(floor_hour(t), t);
}

#[test]
fn tombstone_overdue_after_two_checkpoint_timeouts() {
    let dropped = at("2026-11-17T09:30:00Z");
    let limit = dropped + Span::minutes(10);
    assert!(!tombstone_overdue(1, dropped, limit - US, 300));
    assert!(!tombstone_overdue(1, dropped, limit, 300));
    assert!(tombstone_overdue(1, dropped, limit + US, 300));
    assert!(!tombstone_overdue(0, dropped, limit + Span::hours(1), 300));
}

/// 2-31: the forward decision takes only the clock, the nearest due and the
/// yield; no round state can reach it.
#[test]
fn forward_work_yields_only_to_the_nearest_due() {
    let t = LifecycleTimings::PRODUCTION;
    let now = at("2026-11-17T09:00:00Z");
    let yield_span = Span::minutes(2);
    let cases = [
        (None, true),
        (Some(now + Span::hours(1)), true),
        (Some(now + yield_span + US), true),
        (Some(now + yield_span), true),
        (Some(now + yield_span - US), false),
        (Some(now + Span::seconds(1)), false),
    ];
    for (next_due, allowed) in cases {
        assert_eq!(forward_allowed(now, next_due, &t), allowed, "{next_due:?}");
    }
}

/// 2-31: a deferred standby confirmation starts only if its worst case ends
/// before the nearest due pair (and never inside the forward yield).
#[test]
fn deferred_confirmation_fits_before_the_nearest_due() {
    let t = LifecycleTimings::PRODUCTION;
    let now = at("2026-11-17T09:00:00Z");
    let late = now - Span::minutes(1);
    let early = now + Span::minutes(10);
    let s = Span::seconds;
    // Before standby_end: 60 s replay + 60 s witness + 600 s actor = 720 s.
    let cases = [
        (late, None, true),
        (early, None, true),
        (late, Some(now + s(121)), true),
        (late, Some(now + s(120)), true),
        (late, Some(now + s(119)), false),
        (late, Some(now + s(30)), false),
        (early, Some(now + s(720)), true),
        (early, Some(now + s(719)), false),
        (early, Some(now + s(300)), false),
        // At standby_end exactly the round is not late yet: 60 + 60 + 5.
        (now, Some(now + s(125)), true),
        (now, Some(now + s(124)), false),
    ];
    for (standby_end, next_due, allowed) in cases {
        assert_eq!(
            confirmation_allowed(now, next_due, standby_end, &t),
            allowed,
            "{standby_end} {next_due:?}"
        );
    }
}

/// The figures behind the deferred walk at product timings: past
/// standby_end one confirmation is 5 s probe + 60 s witness + 5 s actor.
#[test]
fn late_confirmation_worst_case_is_inside_the_forward_yield() {
    let t = LifecycleTimings::PRODUCTION;
    let now = at("2026-11-17T09:00:00Z");
    let worst = confirmation_worst_case(now, now - Span::seconds(1), &t);
    assert_eq!(worst, std::time::Duration::from_secs(70));
    assert!(worst <= t.forward_yield);
    let early = confirmation_worst_case(now, now + Span::minutes(10), &t);
    assert_eq!(early, std::time::Duration::from_secs(720));
}

/// 2-31: a long step of a deferred confirmation starts only if it still
/// ends before the nearest due pair.
#[test]
fn a_deferred_step_starts_only_if_it_ends_before_the_due() {
    use std::time::Duration;
    let needed = Duration::from_secs(65);
    let cases = [
        (None, true),
        (Some(Duration::from_secs(66)), true),
        (Some(needed), true),
        (Some(Duration::from_secs(64)), false),
        (Some(Duration::ZERO), false),
    ];
    for (left, fits) in cases {
        assert_eq!(step_fits(left, needed), fits, "{left:?}");
    }
}

/// 2-31: the local instant of a due is bound to when the clock was read; a
/// wait between that read and the use (discovery, a slow query) is not
/// added to the time left.
#[test]
fn local_deadline_counts_from_the_clock_read_not_from_its_use() {
    use std::time::Duration;
    let now = at("2026-11-17T09:00:00Z");
    let read_at = tokio::time::Instant::now();
    std::thread::sleep(Duration::from_millis(50));
    let deadline = local_deadline(read_at, now, now + Span::seconds(120));
    assert_eq!(deadline, Some(read_at + Duration::from_secs(120)));
    let left = deadline
        .expect("representable")
        .saturating_duration_since(tokio::time::Instant::now());
    assert!(
        left <= Duration::from_secs(120) - Duration::from_millis(50),
        "{left:?}"
    );
    // A due already past gives the read instant itself: nothing is left.
    assert_eq!(
        local_deadline(read_at, now, now - Span::seconds(1)),
        Some(read_at)
    );
}

/// 2-31: a due beyond what the monotonic clock can represent never panics;
/// it means no limit at all.
#[test]
fn an_unrepresentable_deadline_is_no_limit() {
    use std::time::Duration;
    let read_at = tokio::time::Instant::now();
    assert_eq!(deadline_after(read_at, Duration::MAX), None);
    assert_eq!(
        deadline_after(read_at, Duration::from_secs(1)),
        Some(read_at + Duration::from_secs(1))
    );
    // The latest representable UTC instant: no panic; where the platform
    // clock can hold it, it is at least that far away.
    let now = at("2026-11-17T09:00:00Z");
    let far = local_deadline(read_at, now, DateTime::<Utc>::MAX_UTC);
    let far_enough = Duration::from_secs(1000 * 365 * 24 * 3600);
    assert!(far.is_none_or(|deadline| deadline - read_at >= far_enough));
}

#[test]
fn an_uncaptured_due_pair_holds_until_its_dispatch_deadline() {
    let t = LifecycleTimings::PRODUCTION;
    let due = at("2026-11-17T09:05:00Z");
    let deadline = due + Span::minutes(1);
    assert!(holds_for_dispatch(due, due, &t));
    assert!(holds_for_dispatch(deadline, due, &t));
    assert!(!holds_for_dispatch(deadline + US, due, &t));
    // Held: a due at or before now is never far enough for forward work.
    assert!(!forward_allowed(due + Span::seconds(5), Some(due), &t));
}

#[test]
fn the_event_hour_of_a_round_comes_back_from_its_operation_id() {
    let dataset = Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
    let t = at("2026-11-13T08:00:00Z");
    let operation = operation_id(dataset, t);
    // Captured at its due, a minute or 29 days late: the same hour.
    for late in [Span::zero(), Span::minutes(1), Span::days(29)] {
        assert_eq!(event_hour_of(dataset, operation, due(t) + late), Some(t));
    }
    // A capture before the due cannot belong to hour t.
    assert_eq!(event_hour_of(dataset, operation, due(t) - US), None);
    // Another dataset never matches.
    let other = Uuid::from_u128(1);
    assert_eq!(event_hour_of(other, operation, due(t)), None);
}
