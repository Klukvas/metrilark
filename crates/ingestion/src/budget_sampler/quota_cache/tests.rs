use super::*;
use chrono::TimeZone;

fn at(y: i32, m: u32, d: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, 0, 0, 0)
        .single()
        .expect("date")
}

fn window(organization: u128) -> QuotaWindow {
    QuotaWindow {
        organization_id: Uuid::from_u128(organization),
        start: Some(at(2026, 1, 1)),
        end: Some(at(2026, 2, 1)),
        last_start: Some(at(2026, 1, 1)),
        trial: false,
    }
}

#[tokio::test(start_paused = true)]
async fn cache_refresh_and_stale_deadlines_use_monotonic_time() {
    let now = Instant::now();
    let cache = WindowCache::default().after_attempt(now, Some(vec![window(1)]));
    let wall = at(2026, 1, 15);
    assert!(!cache.due(now + Duration::from_secs(59), wall));
    assert!(cache.due(now + REFRESH, wall));
    assert_eq!(cache.usable(now + MAX_AGE).len(), 1);
    assert!(
        cache
            .usable(now + MAX_AGE + Duration::from_nanos(1))
            .is_empty()
    );
}

#[tokio::test(start_paused = true)]
async fn refresh_failure_keeps_original_evidence_deadline_and_unknown_success_replaces_it() {
    let start = Instant::now();
    let cache = WindowCache::default().after_attempt(start, Some(vec![window(1)]));
    tokio::time::advance(REFRESH).await;
    let failed = cache.after_attempt(Instant::now(), None);
    assert_eq!(failed.loaded, Some(start));
    assert_eq!(failed.usable(Instant::now()).len(), 1);
    tokio::time::advance(MAX_AGE - REFRESH + Duration::from_nanos(1)).await;
    assert!(failed.usable(Instant::now()).is_empty());
    let unknown = cache.after_attempt(Instant::now(), Some(vec![]));
    assert!(unknown.usable(Instant::now()).is_empty());
    assert_eq!(unknown.loaded, Some(Instant::now()));
}

/// A public record read just before a CP outage is served stale for 360 s
/// from its send; the windows may be a whole refresh older than that record,
/// so quota rows outlive it: 360 s + 60 s from the last successful read.
#[tokio::test(start_paused = true)]
async fn windows_outlive_the_stale_window_of_a_record_read_one_refresh_later() {
    assert_eq!(
        MAX_AGE,
        crate::http::control::STALE_IF_ERROR_TTL + REFRESH,
        "derived from the two lifetimes, not a free number"
    );
    assert_eq!(MAX_AGE, Duration::from_secs(420));
    let read = Instant::now();
    let mut cache = WindowCache::default().after_attempt(read, Some(vec![window(1)]));
    for _ in 0..7 {
        tokio::time::advance(REFRESH).await;
        cache = cache.after_attempt(Instant::now(), None);
        assert_eq!(cache.loaded, Some(read), "a failed read never extends it");
    }
    assert_eq!(cache.usable(read + Duration::from_secs(419)).len(), 1);
    assert_eq!(cache.usable(read + Duration::from_secs(420)).len(), 1);
    assert!(
        cache
            .usable(read + Duration::from_secs(420) + Duration::from_nanos(1))
            .is_empty()
    );
    let reread = read + Duration::from_secs(400);
    let renewed = cache.after_attempt(reread, Some(vec![window(1)]));
    assert_eq!(
        renewed.usable(reread + Duration::from_secs(420)).len(),
        1,
        "a successful read starts the horizon again"
    );
}

#[tokio::test(start_paused = true)]
async fn an_expired_window_refreshes_after_five_seconds() {
    let now = Instant::now();
    let cache = WindowCache::default().after_attempt(now, Some(vec![window(1)]));
    assert!(!cache.due(now + Duration::from_secs(30), at(2026, 1, 31)));
    let expired = at(2026, 2, 1);
    assert!(!cache.due(now + Duration::from_secs(4), expired));
    assert!(
        cache.due(now + EARLY_REFRESH, expired),
        "window_end reached"
    );
}

#[tokio::test(start_paused = true)]
async fn an_unknown_organization_asks_once_until_the_normal_refresh() {
    let now = Instant::now();
    let wall = at(2026, 1, 15);
    let mut cache = WindowCache::default().after_attempt(now, Some(vec![window(1)]));
    let stranger = Uuid::from_u128(2);
    assert_eq!(cache.known(), vec![Uuid::from_u128(1)]);
    cache.note_unknown([stranger]);
    assert!(!cache.due(now + Duration::from_secs(4), wall));
    assert!(cache.due(now + EARLY_REFRESH, wall), "new organization");
    // The CP has no window for it either: remembered as absent.
    let cache = cache.after_attempt(now + EARLY_REFRESH, Some(vec![window(1)]));
    assert!(cache.pending.is_empty());
    assert!(cache.known().contains(&stranger), "not reported again");
    assert!(
        !cache.due(now + Duration::from_secs(59), wall),
        "no early refresh"
    );
    assert!(cache.due(now + REFRESH, wall), "the normal minute");
    // The normal read forgets the absence; the next cycle may ask again once.
    let normal = cache.after_attempt(now + REFRESH, Some(vec![window(1)]));
    assert!(!normal.known().contains(&stranger));
}

#[tokio::test(start_paused = true)]
async fn two_windowless_organizations_in_turn_stop_asking_early() {
    let now = Instant::now();
    let wall = at(2026, 1, 15);
    let mut cache = WindowCache::default().after_attempt(now, Some(vec![window(1)]));
    let (first, second) = (Uuid::from_u128(2), Uuid::from_u128(3));
    let mut at_time = now;
    for organization in [first, second] {
        cache.note_unknown([organization]);
        at_time += EARLY_REFRESH;
        assert!(cache.due(at_time, wall));
        cache = cache.after_attempt(at_time, Some(vec![window(1)]));
    }
    let known = cache.known();
    assert!(
        known.contains(&first) && known.contains(&second),
        "absences accumulate"
    );
    // Later cycles report neither again, so nothing asks before the minute.
    for organization in [first, second] {
        if !cache.known().contains(&organization) {
            cache.note_unknown([organization]);
        }
    }
    assert!(cache.pending.is_empty());
    assert!(!cache.due(now + Duration::from_secs(59), wall));
}

#[tokio::test(start_paused = true)]
async fn too_many_windowless_organizations_stop_early_refreshes() {
    let now = Instant::now();
    let wall = at(2026, 1, 15);
    let mut cache = WindowCache::default().after_attempt(now, Some(vec![]));
    let many = (0..=ABSENT_LIMIT as u128).map(|n| Uuid::from_u128(n + 100));
    cache.note_unknown(many);
    assert_eq!(cache.pending.len(), ABSENT_LIMIT, "pending is bounded");
    let mut cache = cache.after_attempt(now + EARLY_REFRESH, Some(vec![]));
    assert_eq!(cache.absent.len(), ABSENT_LIMIT);
    assert!(!cache.saturated, "exactly full is not yet over");
    cache.note_unknown([Uuid::from_u128(1)]);
    assert_eq!(cache.pending.len(), 1);
    let full = cache.after_attempt(now + EARLY_REFRESH * 2, Some(vec![]));
    assert!(full.saturated, "no room for another absence");
    let mut quiet = full.clone();
    quiet.note_unknown([Uuid::from_u128(5)]);
    assert!(quiet.pending.is_empty());
    assert!(!quiet.due(now + Duration::from_secs(59), wall));
    let normal = quiet.after_attempt(now + REFRESH, Some(vec![]));
    assert!(
        !normal.saturated && normal.absent.is_empty(),
        "the minute starts over"
    );
}

#[tokio::test(start_paused = true)]
async fn failed_early_refreshes_back_off_to_fifteen_seconds() {
    let now = Instant::now();
    let wall = at(2026, 1, 15);
    let mut cache = WindowCache::default().after_attempt(now, Some(vec![window(1)]));
    cache.note_unknown([Uuid::from_u128(2)]);
    assert!(cache.due(now + EARLY_REFRESH, wall));
    for (failures, expected) in [(0, 5), (1, 10), (2, 15), (3, 15), (4, 15), (30, 15)] {
        cache.failures = failures;
        assert_eq!(cache.early(), Duration::from_secs(expected), "{failures}");
    }
    assert_eq!(EARLY_BACKOFF_CAP, Duration::from_secs(15));
    assert!(EARLY_BACKOFF_CAP < REFRESH, "well below the normal minute");
    let failed = cache.after_attempt(now + EARLY_REFRESH, None);
    assert!(!failed.pending.is_empty(), "a failed read keeps asking");
    let answered = failed.after_attempt(now + REFRESH, Some(vec![]));
    assert_eq!(answered.failures, 0);
}

const TICK: Duration = Duration::from_secs(5);

/// The sampler leader's 5 s tick against a CP that is down until `back`:
/// every tick reports the counted organization again, as the cycle does while
/// the cache knows nothing. Returns the attempts and when the first one
/// succeeded.
fn outage(back: Duration, ticks: u32) -> (Vec<Duration>, Option<Duration>) {
    outage_jittered(back, ticks, |_| Duration::ZERO)
}

/// As [`outage`], but `prepare` takes its clock `offset(tick)` into each tick:
/// after the clock query and the key step (`cycle.rs:63-67`), whose length
/// varies. Offsets stay below one tick (ticks that finish within 5 s).
fn outage_jittered(
    back: Duration,
    ticks: u32,
    offset: impl Fn(u32) -> Duration,
) -> (Vec<Duration>, Option<Duration>) {
    let start = Instant::now();
    let wall = at(2026, 1, 15);
    let mut cache = WindowCache::default();
    let mut attempts = Vec::new();
    let mut answered = None;
    for tick in 0..ticks {
        let elapsed = TICK * tick + offset(tick);
        let now = start + elapsed;
        if cache.windows.is_empty() {
            cache.note_unknown([Uuid::from_u128(1)]);
        }
        if !cache.due(now, wall) {
            continue;
        }
        attempts.push(elapsed);
        let read = (elapsed >= back).then(|| vec![window(1)]);
        if read.is_some() && answered.is_none() {
            answered = Some(elapsed);
        }
        cache = cache.after_attempt(now, read);
    }
    (attempts, answered)
}

/// The longest gap between two reads during an outage, so the longest wait
/// for the first read after the CP returns: on exact ticks the first minute
/// spends its three early reads at 10, 25 and 40 s and the normal read
/// follows at 60 s (20 s); with tick jitter that normal read can slip one
/// tick, to 65 s.
const WORST_GAP: Duration = Duration::from_secs(25);

fn gaps_until(attempts: &[Duration], answered: Duration) -> Vec<Duration> {
    let until: Vec<_> = attempts.iter().filter(|at| **at <= answered).collect();
    until.windows(2).map(|pair| *pair[1] - *pair[0]).collect()
}

/// A cold start while the CP is down (the `control_pg_pause_cold` drill):
/// whenever the CP comes back, the windows are read within [`WORST_GAP`],
/// not up to a minute later.
#[tokio::test(start_paused = true)]
async fn after_an_outage_the_windows_are_read_within_the_worst_gap() {
    for back_ms in (1_000..=300_000).step_by(700) {
        let back = Duration::from_millis(back_ms);
        let (attempts, answered) = outage(back, 80);
        let answered = answered.expect("the CP came back");
        assert!(
            answered - back <= WORST_GAP,
            "CP back {back:?}, read {answered:?}"
        );
        let gaps = gaps_until(&attempts, answered);
        assert!(
            gaps.iter().all(|gap| *gap <= Duration::from_secs(20)),
            "{gaps:?}"
        );
    }
}

/// Tick jitter: `prepare` takes its clock at a varying point of the tick, so
/// a check of `since >= 15 s` or `>= 60 s` can miss by a hair and wait one
/// more tick. The worst gap is then 25 s, never more, and it is reachable:
/// reads late in their ticks at 0, 10, 25 and 40 s, then the normal read on a
/// tick that starts early misses 60 s and comes at 65 s.
#[tokio::test(start_paused = true)]
async fn tick_jitter_stretches_the_worst_gap_to_twenty_five_seconds() {
    let late = Duration::from_millis(4_900);
    let adversarial = |tick: u32| if tick == 12 { Duration::ZERO } else { late };
    let (attempts, _) = outage_jittered(Duration::from_secs(3_600), 20, adversarial);
    let gaps = gaps_until(&attempts, Duration::MAX);
    assert_eq!(gaps.iter().max(), Some(&WORST_GAP), "{attempts:?}");
    // Pseudo-random offsets below one tick, many seeds and return times.
    for seed in 1..=50_u64 {
        let offset = move |tick: u32| {
            let mixed = (seed ^ u64::from(tick))
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            Duration::from_millis((mixed >> 33) % 5_000)
        };
        for back_s in (7..=200).step_by(13) {
            let back = Duration::from_secs(back_s);
            let (attempts, answered) = outage_jittered(back, 80, offset);
            let answered = answered.expect("the CP came back");
            assert!(answered - back <= WORST_GAP, "seed {seed}, back {back_s} s");
            let gaps = gaps_until(&attempts, answered);
            assert!(
                gaps.iter().all(|gap| *gap <= WORST_GAP),
                "seed {seed}: {gaps:?}"
            );
        }
    }
}

/// During a long outage: 5, 10, 15, 15, ... seconds after each failure and
/// at most four reads a minute (one normal read and three early ones); the
/// first minute has two reads 10 s apart.
#[tokio::test(start_paused = true)]
async fn a_long_outage_costs_at_most_four_reads_a_minute() {
    let (attempts, answered) = outage(Duration::from_secs(3_600), 600);
    assert_eq!(answered, None);
    let first: Vec<u64> = attempts.iter().take(6).map(Duration::as_secs).collect();
    assert_eq!(first, [0, 10, 25, 40, 60, 75], "the start of the outage");
    let gaps: Vec<u64> = attempts
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).as_secs())
        .collect();
    assert!(gaps.iter().all(|gap| (10..=20).contains(gap)), "{gaps:?}");
    for minute in 0..49_u64 {
        let reads = attempts
            .iter()
            .filter(|at| (minute * 60..(minute + 1) * 60).contains(&at.as_secs()))
            .count();
        assert!(reads <= 4, "minute {minute}: {reads} reads");
    }
}

/// An ordinary start reads at once; after a success, with nothing to ask
/// early, the period is the normal minute again.
#[tokio::test(start_paused = true)]
async fn a_healthy_start_reads_at_once_and_then_every_minute() {
    let now = Instant::now();
    let wall = at(2026, 1, 15);
    assert!(WindowCache::default().due(now, wall), "never attempted");
    let (attempts, answered) = outage(Duration::ZERO, 60);
    assert_eq!(answered, Some(Duration::ZERO));
    let seconds: Vec<u64> = attempts.iter().map(Duration::as_secs).collect();
    assert_eq!(seconds, [0, 60, 120, 180, 240]);
    let recovered = {
        let failed = WindowCache::default().after_attempt(now, None);
        let failed = failed.after_attempt(now + Duration::from_secs(10), None);
        failed.after_attempt(now + Duration::from_secs(25), Some(vec![window(1)]))
    };
    assert_eq!(recovered.failures, 0);
    let answered_at = now + Duration::from_secs(25);
    assert!(!recovered.due(answered_at + Duration::from_secs(34), wall));
    assert!(
        recovered.due(now + REFRESH, wall),
        "the normal minute counts from the last normal read"
    );
}

#[tokio::test(start_paused = true)]
async fn a_failing_cp_is_reported_once_a_minute() {
    let now = Instant::now();
    let mut cache = WindowCache::default();
    assert!(cache.report(now));
    assert!(!cache.report(now + Duration::from_secs(5)));
    assert!(!cache.report(now + Duration::from_secs(59)));
    assert!(cache.report(now + REPORT_EVERY));
}

/// What one cycle reports: up to 64 counted organizations the cache neither
/// has nor knows absent, in organization order (the product query).
fn cycle(cache: &mut WindowCache, counted: &[Uuid]) {
    let known: BTreeSet<Uuid> = cache.known().into_iter().collect();
    let unknown: Vec<Uuid> = counted
        .iter()
        .filter(|organization| !known.contains(organization))
        .take(64)
        .copied()
        .collect();
    cache.note_unknown(unknown);
}

#[tokio::test(start_paused = true)]
async fn many_windowless_organizations_ask_early_at_most_three_times_a_minute() {
    let start = Instant::now();
    let wall = at(2026, 1, 15);
    let counted: Vec<Uuid> = (0..1_000_u128).map(|n| Uuid::from_u128(n + 100)).collect();
    let mut cache = WindowCache::default().after_attempt(start, Some(vec![window(1)]));
    for minute in 0..3_u32 {
        let mut early = 0;
        for tick in 1..=12_u32 {
            let now = start + REFRESH * minute + EARLY_REFRESH * tick;
            cycle(&mut cache, &counted);
            if cache.due(now, wall) {
                if tick < 12 {
                    early += 1;
                }
                cache = cache.after_attempt(now, Some(vec![window(1)]));
            }
        }
        assert!(
            (1..=EARLY_UNKNOWN_LIMIT).contains(&early),
            "minute {minute}: {early} early reads"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn evidence_is_atomic_before_on_and_after_ttl_and_distinguishes_confirmed_empty() {
    let now = Instant::now();
    let wall = at(2026, 1, 15);
    assert!(WindowCache::default().evidence(now, wall).is_none());
    let cache = WindowCache::default().after_attempt(now, Some(vec![window(1)]));
    assert_eq!(
        cache.evidence(now + MAX_AGE - Duration::from_nanos(1), wall),
        Some(WindowEvidence {
            windows: cache.windows.clone(),
            skipped: 0
        })
    );
    assert_eq!(
        cache.evidence(now + MAX_AGE, wall),
        Some(WindowEvidence {
            windows: cache.windows.clone(),
            skipped: 0
        })
    );
    assert!(
        cache
            .evidence(now + MAX_AGE + Duration::from_nanos(1), wall)
            .is_none()
    );
    let empty = cache.after_attempt(now, Some(vec![]));
    assert_eq!(
        empty.evidence(now + MAX_AGE, wall),
        Some(WindowEvidence {
            windows: Vec::new(),
            skipped: 0
        })
    );
    assert!(
        empty
            .evidence(now + MAX_AGE + Duration::from_nanos(1), wall)
            .is_none()
    );
}

#[tokio::test(start_paused = true)]
async fn failed_rollover_refresh_does_not_masquerade_as_confirmed_empty() {
    let now = Instant::now();
    let cache = WindowCache::default().after_attempt(now, Some(vec![window(1)]));
    let end = at(2026, 2, 1);
    assert!(
        cache
            .evidence(now, end - chrono::Duration::nanoseconds(1))
            .is_some()
    );
    let failed = cache.after_attempt(now + EARLY_REFRESH, None);
    let evidence = failed.evidence(now + EARLY_REFRESH, end).unwrap();
    assert_eq!(
        evidence.windows,
        vec![window(1)],
        "2-38: the window that ended keeps its own publication until the CP read catches up"
    );
    assert_eq!(evidence.skipped, 0, "that publication is complete");
    assert_eq!(
        failed.usable(now + EARLY_REFRESH).len(),
        1,
        "ordinary accounting retains its existing TTL behavior"
    );
    let confirmed = failed.after_attempt(now + REFRESH, Some(vec![]));
    assert_eq!(
        confirmed.evidence(now + REFRESH, end),
        Some(WindowEvidence {
            windows: Vec::new(),
            skipped: 0
        }),
        "successful CP absence is confirmed emptiness"
    );
}

#[tokio::test(start_paused = true)]
async fn mixed_expired_windows_keep_healthy_evidence_and_count_only_missing_organizations() {
    let now = Instant::now();
    let mut healthy = window(2);
    healthy.end = Some(at(2026, 3, 1));
    // A conflicting CP image (2-03) has no bounds at all: it is the one window
    // this publication cannot carry, expired or not.
    let unavailable = QuotaWindow {
        organization_id: Uuid::from_u128(3),
        start: None,
        end: None,
        last_start: None,
        trial: false,
    };
    let cache = WindowCache::default()
        .after_attempt(now, Some(vec![window(1), healthy.clone(), unavailable]));
    let evidence = cache
        .evidence(now, at(2026, 2, 1))
        .expect("healthy publication remains usable");
    assert_eq!(
        evidence.windows,
        vec![window(1), healthy],
        "the window that ended is published beside the active one"
    );
    assert_eq!(evidence.skipped, 1, "only the window without bounds");
}

#[tokio::test(start_paused = true)]
async fn unknown_discovery_prevents_empty_heartbeat_until_successful_refresh() {
    let now = Instant::now();
    let wall = at(2026, 1, 15);
    let mut cache = WindowCache::default().after_attempt(now, Some(vec![]));
    let publication = cache
        .counted_evidence(now, wall, [Uuid::from_u128(7)])
        .unwrap();
    assert_eq!(
        publication.skipped, 1,
        "same-cycle unknown blocks empty heartbeat"
    );
    let failed = cache.after_attempt(now + EARLY_REFRESH, None);
    assert_eq!(
        failed.evidence(now + EARLY_REFRESH, wall).unwrap().skipped,
        1
    );
    let answered = failed.after_attempt(now + REFRESH, Some(vec![]));
    assert_eq!(answered.evidence(now + REFRESH, wall).unwrap().skipped, 0);
}

#[tokio::test(start_paused = true)]
async fn discoveries_beyond_cache_caps_stay_incomplete_across_failed_refresh() {
    let now = Instant::now();
    let wall = at(2026, 1, 15);
    for saturated in [false, true] {
        let mut cache = WindowCache::default().after_attempt(now, Some(vec![]));
        cache.saturated = saturated;
        cache.note_unknown((0..=ABSENT_LIMIT as u128).map(Uuid::from_u128));
        assert!(cache.unresolved);
        let skipped = cache.evidence(now, wall).unwrap().skipped;
        assert!(skipped > 0);
        let failed = cache.after_attempt(now + EARLY_REFRESH, None);
        assert_eq!(
            failed.evidence(now + EARLY_REFRESH, wall).unwrap().skipped,
            skipped
        );
        let answered = failed.after_attempt(now + REFRESH, Some(vec![]));
        assert_eq!(answered.evidence(now + REFRESH, wall).unwrap().skipped, 0);
    }
}

/// The windowless prune (2-35) needs a usable CP read: never before the first
/// one or after it aged out, and a listed organization is never windowless,
/// even when its window has ended or conflicts.
#[tokio::test(start_paused = true)]
async fn only_a_usable_read_lists_organizations_for_the_windowless_prune() {
    let now = Instant::now();
    assert_eq!(WindowCache::default().listed(now), None, "no read yet");
    let unavailable = QuotaWindow {
        start: None,
        end: None,
        ..window(2)
    };
    let cache = WindowCache::default().after_attempt(now, Some(vec![window(1), unavailable]));
    let listed = cache.listed(now + MAX_AGE).expect("usable read");
    assert_eq!(listed, [Uuid::from_u128(1), Uuid::from_u128(2)]);
    let failed = cache.after_attempt(now + REFRESH, None);
    assert!(
        failed.listed(now + REFRESH).is_some(),
        "the last read serves until MAX_AGE"
    );
    assert_eq!(failed.listed(now + MAX_AGE + Duration::from_nanos(1)), None);
    let empty = WindowCache::default().after_attempt(now, Some(Vec::new()));
    assert_eq!(
        empty.listed(now),
        Some(Vec::new()),
        "a read that lists nobody"
    );
}

#[tokio::test(start_paused = true)]
async fn a_new_organization_refused_by_admission_is_read_within_seconds() {
    let start = Instant::now();
    let wall = at(2026, 1, 15);
    let mut cache = WindowCache::default().after_attempt(start, Some(vec![window(1)]));
    cache.note_refused([Uuid::from_u128(1)]);
    assert!(
        !cache.due(start + Duration::from_secs(59), wall),
        "a cached organization asks nothing early"
    );
    cache.note_refused([Uuid::from_u128(2)]);
    assert!(!cache.due(start + Duration::from_secs(4), wall));
    let read = start + EARLY_REFRESH;
    assert!(cache.due(read, wall), "five seconds, not the minute read");
    let cache = cache.after_attempt(read, Some(vec![window(1), window(2)]));
    assert_eq!(cache.usable(read).len(), 2, "its window is published next");
    assert!(
        !cache.due(read + Duration::from_secs(30), wall),
        "answered once"
    );
}

#[tokio::test(start_paused = true)]
async fn admission_refusals_never_turn_early_reads_into_a_storm() {
    let start = Instant::now();
    let wall = at(2026, 1, 15);
    let mut cache = WindowCache::default().after_attempt(start, Some(vec![window(1)]));
    let mut reads = Vec::new();
    // A refused new (or windowless) organization every 100 ms for a minute.
    for tick in 1..600_u64 {
        let now = start + Duration::from_millis(100 * tick);
        cache.note_refused([Uuid::from_u128(1000 + u128::from(tick))]);
        if cache.due(now, wall) {
            reads.push(now);
            cache = cache.after_attempt(now, Some(vec![window(1)]));
        }
    }
    assert_eq!(reads.len(), EARLY_UNKNOWN_LIMIT as usize);
    assert!(
        reads
            .windows(2)
            .all(|pair| pair[1].duration_since(pair[0]) >= EARLY_REFRESH)
    );
    // Absent after its early read: refused again, it waits for the minute read.
    let absent = Uuid::from_u128(1001);
    let mut quiet = WindowCache::default().after_attempt(start, Some(vec![window(1)]));
    quiet.note_refused([absent]);
    quiet = quiet.after_attempt(start + EARLY_REFRESH, Some(vec![window(1)]));
    quiet.note_refused([absent]);
    assert!(!quiet.due(start + Duration::from_secs(59), wall));
}
