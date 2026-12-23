use super::*;
use chrono::{Duration, TimeZone};
use metrilark_control::goal::StepKind;

fn raw(
    visitor: u64,
    name: &str,
    accepted: DateTime<Utc>,
    occurred: DateTime<Utc>,
    path: &str,
    event_id: &str,
) -> FunnelEvent {
    FunnelEvent {
        source_class: SourceClass::PublicBrowser,
        event_id: event_id.into(),
        accepted_at: accepted,
        analytic_date: accepted.date_naive(),
        batch_index: 0,
        visitor_id: Some(visitor),
        name: name.into(),
        t_raw: occurred,
        path: path.into(),
        device_type: DeviceType::Desktop,
        bill_class: BillClass::Billable,
    }
}

fn page(path: &str) -> StepMatch {
    StepMatch {
        kind: StepKind::Pageview,
        path: Some(path.into()),
        name: None,
        source_class: None,
    }
}

fn event(name: &str) -> StepMatch {
    StepMatch {
        kind: StepKind::Event,
        path: None,
        name: Some(name.into()),
        source_class: None,
    }
}

#[test]
fn golden_11_order_visit_window() {
    // v1 reverse order → level 1; v2/v3 complete → level 3.
    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let events = vec![
        raw(
            1,
            "pageview",
            t0,
            t0 - Duration::seconds(2),
            "/welcome",
            "e1",
        ),
        raw(
            2,
            "pageview",
            t0,
            t0 - Duration::seconds(2),
            "/pricing",
            "e4",
        ),
        raw(
            3,
            "pageview",
            t0,
            t0 - Duration::seconds(2),
            "/pricing",
            "e8",
        ),
        raw(
            1,
            "signup",
            t0 + Duration::minutes(1),
            t0 + Duration::minutes(1) - Duration::seconds(2),
            "/",
            "e2",
        ),
        raw(
            2,
            "pageview",
            t0 + Duration::minutes(1),
            t0 + Duration::minutes(1) - Duration::seconds(2),
            "/welcome",
            "e5",
        ),
        raw(
            1,
            "pageview",
            t0 + Duration::minutes(2),
            t0 + Duration::minutes(2) - Duration::seconds(2),
            "/pricing",
            "e3",
        ),
        raw(
            2,
            "signup",
            t0 + Duration::minutes(2),
            t0 + Duration::minutes(2) - Duration::seconds(2),
            "/",
            "e6",
        ),
        raw(
            2,
            "pageview",
            t0 + Duration::minutes(3),
            t0 + Duration::minutes(3) - Duration::seconds(2),
            "/welcome",
            "e7",
        ),
        raw(
            3,
            "signup",
            t0 + Duration::minutes(5),
            t0 + Duration::minutes(5) - Duration::seconds(2),
            "/",
            "e9",
        ),
        raw(
            3,
            "pageview",
            t0 + Duration::minutes(20),
            t0 + Duration::minutes(20) - Duration::seconds(2),
            "/welcome",
            "ea",
        ),
    ];
    let steps = vec![page("/pricing"), event("signup"), page("/welcome")];
    let counts = compute_funnel_counts(&events, &steps, FunnelWindow::Visit);
    assert_eq!(counts.visitors, vec![3, 2, 2]);
    let assembled = assemble_funnel(FunnelWindow::Visit, &steps, Some(&counts), true, false);
    assert_eq!(assembled["conversion_rate"], 0.6667);
    assert_eq!(assembled["numerator"], 2);
    assert_eq!(assembled["denominator"], 3);
    assert_eq!(assembled["steps"][1]["dropoff"], 1);
    assert_eq!(assembled["steps"][2]["dropoff"], 0);
}

#[test]
fn golden_18_restart_and_windows() {
    let events = vec![
        raw(
            3,
            "pageview",
            Utc.with_ymd_and_hms(2026, 11, 11, 6, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 11, 11, 5, 59, 58).unwrap(),
            "/pricing",
            "e6",
        ),
        raw(
            1,
            "pageview",
            Utc.with_ymd_and_hms(2026, 11, 11, 8, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 11, 11, 7, 59, 58).unwrap(),
            "/pricing",
            "e1",
        ),
        raw(
            1,
            "pageview",
            Utc.with_ymd_and_hms(2026, 11, 11, 8, 50, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 11, 11, 8, 49, 58).unwrap(),
            "/pricing",
            "e2",
        ),
        raw(
            1,
            "signup",
            Utc.with_ymd_and_hms(2026, 11, 11, 9, 10, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 11, 11, 9, 9, 58).unwrap(),
            "/",
            "e3",
        ),
        raw(
            2,
            "pageview",
            Utc.with_ymd_and_hms(2026, 11, 11, 12, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 11, 11, 11, 59, 58).unwrap(),
            "/pricing",
            "e4",
        ),
        raw(
            2,
            "signup",
            Utc.with_ymd_and_hms(2026, 11, 11, 13, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 11, 11, 12, 59, 58).unwrap(),
            "/",
            "e5",
        ),
        raw(
            3,
            "signup",
            Utc.with_ymd_and_hms(2026, 11, 11, 13, 30, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 11, 11, 13, 29, 58).unwrap(),
            "/",
            "e7",
        ),
    ];
    let steps = vec![page("/pricing"), event("signup")];
    assert_eq!(
        compute_funnel_counts(&events, &steps, FunnelWindow::OneHour).visitors,
        vec![3, 2]
    );
    assert_eq!(
        compute_funnel_counts(&events, &steps, FunnelWindow::Visit).visitors,
        vec![3, 1]
    );
    assert_eq!(
        compute_funnel_counts(&events, &steps, FunnelWindow::SixHours).visitors,
        vec![3, 2]
    );
    assert_eq!(
        compute_funnel_counts(&events, &steps, FunnelWindow::Day).visitors,
        vec![3, 3]
    );
    // Greedy-from-first-only would miss v1 level 2 under 1h.
    let only_first = {
        // Manually: first pricing at 08:00 → signup 70m later out of 1h → level 1.
        // Engine restarts at 08:50 → level 2.
        compute_funnel_counts(
            &events
                .iter()
                .filter(|e| e.visitor_id == Some(1))
                .cloned()
                .collect::<Vec<_>>(),
            &steps,
            FunnelWindow::OneHour,
        )
    };
    assert_eq!(only_first.visitors, vec![1, 1]);
}

#[test]
fn golden_25_repeated_steps_and_no_denominator() {
    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let mut events = Vec::new();
    for i in 1u64..=30 {
        events.push(raw(i, "signup", t0, t0, "/", &format!("e{i:02}")));
    }
    // Second signup for v1 → level 2.
    events.push(raw(1, "signup", t0, t0, "/", "e31"));
    let steps = vec![event("signup"), event("signup")];
    let counts = compute_funnel_counts(&events, &steps, FunnelWindow::Day);
    assert_eq!(counts.visitors, vec![30, 1]);
    let assembled = assemble_funnel(FunnelWindow::Day, &steps, Some(&counts), true, false);
    assert_eq!(assembled["conversion_rate"], 0.0333);
    assert_eq!(assembled["low_sample"], false);
    assert_eq!(assembled["steps"][1]["dropoff"], 29);

    let missing = vec![event("missing"), event("signup")];
    let empty = compute_funnel_counts(&events, &missing, FunnelWindow::Day);
    assert_eq!(empty.visitors, vec![0, 0]);
    let null_conv = assemble_funnel(FunnelWindow::Day, &missing, Some(&empty), true, false);
    assert!(null_conv["conversion_rate"].is_null());
    assert_eq!(null_conv["reason"], "no_denominator");
    assert_eq!(null_conv["numerator"], 0);
    assert_eq!(null_conv["denominator"], 0);
    assert_eq!(null_conv["low_sample"], true);
}

#[test]
fn assemble_null_priority_gap_over_timezone() {
    let steps = vec![page("/a"), page("/b")];
    let out = assemble_funnel(FunnelWindow::Visit, &steps, None, false, true);
    assert_eq!(out["reason"], "data_unavailable");
    assert!(out["steps"].is_null());
    assert!(out.get("numerator").is_none());
    let tz = assemble_funnel(FunnelWindow::Visit, &steps, None, false, false);
    assert_eq!(tz["reason"], "timezone_differs_from_project");
    assert!(tz.get("numerator").is_none());
}

/// The pre-M1 restart search, kept verbatim as the reference semantics:
/// restart from every step-1 event, greedy earliest match per step inside the
/// window of that start, one event closes at most one step.
fn reference_max_level(
    events: &[level::Sessionized<'_>],
    steps: &[StepMatch],
    window: FunnelWindow,
) -> usize {
    let mut best = 0usize;
    for (start_i, start) in events.iter().enumerate() {
        if !level::matches_step(start.event, &steps[0]) {
            continue;
        }
        let mut reached = 1usize;
        let mut used = vec![false; events.len()];
        used[start_i] = true;
        let mut cursor = start_i;
        for step in steps.iter().skip(1) {
            let found = events.iter().enumerate().find(|(j, candidate)| {
                !used[*j]
                    && *j > cursor
                    && level::matches_step(candidate.event, step)
                    && level::within_window(start, candidate, window)
            });
            match found {
                Some((j, _)) => {
                    used[j] = true;
                    cursor = j;
                    reached += 1;
                }
                None => break,
            }
        }
        best = best.max(reached);
    }
    best
}

fn levels(events: &[FunnelEvent], steps: &[StepMatch], window: FunnelWindow) -> (usize, usize) {
    let mut group: Vec<&FunnelEvent> = events.iter().collect();
    group.sort_by(|a, b| order_key(a).cmp(&order_key(b)));
    let sessionized = level::sessionize(&group);
    (
        level::max_level(&sessionized, steps, window),
        reference_max_level(&sessionized, steps, window),
    )
}

const WINDOWS: [FunnelWindow; 4] = [
    FunnelWindow::Visit,
    FunnelWindow::OneHour,
    FunnelWindow::SixHours,
    FunnelWindow::Day,
];

/// Deterministic xorshift64 so the randomized cases are reproducible.
struct Xorshift(u64);

impl Xorshift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

fn random_visitor_day(rng: &mut Xorshift) -> Vec<FunnelEvent> {
    // Gaps straddle every window and visit boundary, including exact edges.
    let gaps = [
        Duration::zero(),
        Duration::seconds(1),
        Duration::minutes(10),
        Duration::minutes(30),
        Duration::minutes(30) + Duration::microseconds(1),
        Duration::minutes(59),
        Duration::hours(1),
        Duration::hours(1) + Duration::microseconds(1),
        Duration::hours(2),
        Duration::hours(6),
    ];
    let kinds = [
        ("pageview", "/a"),
        ("pageview", "/b"),
        ("pageview", "/c"),
        ("signup", "/"),
        ("buy", "/"),
    ];
    let mut accepted = Utc.with_ymd_and_hms(2026, 11, 11, 0, 0, 0).unwrap();
    let count = rng.below(24) as usize;
    (0..count)
        .map(|i| {
            accepted += gaps[rng.below(gaps.len() as u64) as usize];
            // Occasionally a late `t_raw` to exercise the running-max `t_eff`.
            let occurred = if rng.below(5) == 0 {
                accepted - Duration::minutes(rng.below(90) as i64)
            } else {
                accepted
            };
            let (name, path) = kinds[rng.below(kinds.len() as u64) as usize];
            let mut event = raw(1, name, accepted, occurred, path, &format!("e{i:03}"));
            event.analytic_date = NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
            event.batch_index = rng.below(3) as u16;
            event
        })
        .collect()
}

fn random_steps(rng: &mut Xorshift) -> Vec<StepMatch> {
    let pool = [
        page("/a"),
        page("/b"),
        page("/c"),
        event("signup"),
        event("buy"),
    ];
    let len = 2 + rng.below(4) as usize;
    (0..len)
        .map(|_| pool[rng.below(pool.len() as u64) as usize].clone())
        .collect()
}

#[test]
fn single_pass_matches_restart_reference_on_random_visitor_days() {
    let mut rng = Xorshift(0x9E37_79B9_7F4A_7C15);
    let mut deep_chains = 0;
    let mut window_sensitive = 0;
    for case in 0..3000 {
        let events = random_visitor_day(&mut rng);
        let steps = random_steps(&mut rng);
        let per_window: Vec<usize> = WINDOWS
            .iter()
            .map(|&window| {
                let (fast, reference) = levels(&events, &steps, window);
                assert_eq!(
                    fast, reference,
                    "case {case} window {window:?} steps {steps:?} events {events:?}"
                );
                reference
            })
            .collect();
        deep_chains += usize::from(per_window.iter().any(|&l| l >= 3));
        window_sensitive += usize::from(per_window.iter().any(|&l| l != per_window[0]));
    }
    // Guard against a generator that only produces trivial days.
    assert!(deep_chains > 100, "deep chains: {deep_chains}");
    assert!(
        window_sensitive > 100,
        "window-sensitive: {window_sensitive}"
    );
}

#[test]
fn single_pass_matches_reference_on_edge_cases() {
    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 8, 0, 0).unwrap();
    let at = |minutes: i64, name: &str, path: &str, id: &str| {
        raw(
            1,
            name,
            t0 + Duration::minutes(minutes),
            t0 + Duration::minutes(minutes),
            path,
            id,
        )
    };
    let cases: Vec<(Vec<FunnelEvent>, Vec<StepMatch>)> = vec![
        // Empty day and step 1 never fires.
        (vec![], vec![page("/a"), event("signup")]),
        (
            vec![at(0, "signup", "/", "e1")],
            vec![page("/a"), event("signup")],
        ),
        // Repeated steps: three identical steps, two events → level 2.
        (
            vec![at(0, "signup", "/", "e1"), at(1, "signup", "/", "e2")],
            vec![event("signup"), event("signup"), event("signup")],
        ),
        // Restart from second step 1 (fixture 18 shape): 1h window inclusive.
        (
            vec![
                at(0, "pageview", "/a", "e1"),
                at(50, "pageview", "/a", "e2"),
                at(110, "signup", "/", "e3"),
            ],
            vec![page("/a"), event("signup")],
        ),
        // Step 2 before step 1 does not count; a later step 2 does.
        (
            vec![
                at(0, "signup", "/", "e1"),
                at(1, "pageview", "/a", "e2"),
                at(2, "pageview", "/b", "e3"),
                at(3, "signup", "/", "e4"),
            ],
            vec![page("/a"), event("signup"), page("/b")],
        ),
        // Same accepted_at: order falls back to batch_index, then event_id.
        (
            vec![
                at(0, "signup", "/", "e2"),
                at(0, "pageview", "/a", "e1"),
                at(0, "pageview", "/b", "e3"),
            ],
            vec![page("/a"), event("signup"), page("/b")],
        ),
    ];
    for (events, steps) in cases {
        for window in WINDOWS {
            let (fast, reference) = levels(&events, &steps, window);
            assert_eq!(fast, reference, "window {window:?} steps {steps:?}");
        }
    }
}

#[test]
fn window_edge_is_inclusive_and_one_microsecond_past_is_out() {
    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 8, 0, 0).unwrap();
    let steps = vec![page("/a"), event("signup")];
    for (window, span) in [
        (FunnelWindow::OneHour, Duration::hours(1)),
        (FunnelWindow::SixHours, Duration::hours(6)),
    ] {
        let edge = vec![
            raw(1, "pageview", t0, t0, "/a", "e1"),
            raw(1, "signup", t0 + span, t0 + span, "/", "e2"),
        ];
        assert_eq!(levels(&edge, &steps, window), (2, 2), "{window:?} edge");
        let past = t0 + span + Duration::microseconds(1);
        let late = vec![
            raw(1, "pageview", t0, t0, "/a", "e1"),
            raw(1, "signup", past, past, "/", "e2"),
        ];
        assert_eq!(levels(&late, &steps, window), (1, 1), "{window:?} past");
    }
}

#[test]
fn fifty_thousand_step_one_events_finish_in_one_pass() {
    // Pre-M1 search was O(step-1 events × events × steps): ~2.5e9 probes here.
    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 0, 0, 0).unwrap();
    let mut events: Vec<FunnelEvent> = (0..50_000)
        .map(|i| {
            let at = t0 + Duration::seconds(i);
            raw(1, "pageview", at, at, "/pricing", &format!("p{i:05}"))
        })
        .collect();
    let end = t0 + Duration::seconds(50_000);
    events.push(raw(1, "signup", end, end, "/", "s"));
    let steps = vec![page("/pricing"), event("signup"), page("/welcome")];

    let started = std::time::Instant::now();
    let counts = compute_funnel_counts(&events, &steps, FunnelWindow::Day);
    let elapsed = started.elapsed();

    assert_eq!(counts.visitors, vec![1, 1, 0]);
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "single pass took {elapsed:?}"
    );
}

#[test]
fn per_day_counts_sum_to_whole_period_counts() {
    let day1 = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let day2 = Utc.with_ymd_and_hms(2026, 11, 12, 10, 0, 0).unwrap();
    let first = vec![
        raw(1, "pageview", day1, day1, "/a", "e1"),
        raw(1, "signup", day1, day1, "/", "e2"),
        raw(2, "pageview", day1, day1, "/a", "e3"),
    ];
    let second = vec![
        raw(1, "pageview", day2, day2, "/a", "e4"),
        raw(2, "pageview", day2, day2, "/a", "e5"),
        raw(2, "signup", day2, day2, "/", "e6"),
    ];
    let steps = vec![page("/a"), event("signup")];
    let whole: Vec<FunnelEvent> = first.iter().chain(&second).cloned().collect();
    let summed = compute_funnel_counts(&first, &steps, FunnelWindow::Day)
        .plus(&compute_funnel_counts(&second, &steps, FunnelWindow::Day));
    assert_eq!(
        summed,
        compute_funnel_counts(&whole, &steps, FunnelWindow::Day)
    );
    assert_eq!(summed.visitors, vec![4, 2]);
}
