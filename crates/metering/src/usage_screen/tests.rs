use chrono::{Duration, TimeZone};

use super::*;

fn at(day: u32, hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap()
}

fn project(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn signed(accepted: i64, billable: i64, trusted: i64) -> MirrorCounts {
    MirrorCounts {
        prod_accepted: accepted,
        prod_billable: billable,
        trusted_billable: trusted,
        bot: accepted - billable,
        staging: 0,
        diagnostic: 0,
    }
}

fn paid_window() -> WindowInput {
    WindowInput {
        kind: PlanKind::Paid,
        start: at(1, 0),
        end: Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap(),
        credit: 500,
    }
}

fn paid_terms() -> PlanTerms {
    PlanTerms {
        plan_id: "growth".into(),
        name: "Growth".into(),
        included_events: Some(1_000_000),
        stop_point_pct: Some(120),
        trusted_stop_pct: Some(150),
        tolerance: Some(20_000),
        staging_limit: Some(100_000),
    }
}

fn inputs(rows: Vec<MirrorProjectRow>) -> UsageInputs {
    let labels = rows
        .iter()
        .map(|row| (row.project_id, ProjectLabel::Named("site".into())))
        .collect();
    UsageInputs {
        now: at(8, 12),
        window: Some(paid_window()),
        plan: Some(paid_terms()),
        mirror_state: Some(MirrorState {
            stop_state: Vec::new(),
            mirrored_at: at(8, 11),
        }),
        project_rows: rows,
        labels,
        latest_flush: Some(at(8, 12) - Duration::seconds(20)),
        ledger: LedgerTotal {
            sealed_until: Some(at(8, 10)),
            billable_units: 0,
        },
    }
}

fn row(n: u128, counts: MirrorCounts) -> MirrorProjectRow {
    MirrorProjectRow {
        project_id: project(n),
        counts,
    }
}

/// Council 3-15 / S3-03, level 1 and level 2 on one seeded mirror: the
/// signed sums keep the order, the clamped answer does not promise it, and
/// its organization total is still the sum of its clamped rows.
#[test]
fn signed_sums_stay_nested_while_the_clamped_answer_only_sums_its_rows() {
    // After a seed one project carries a negative billable row and another a
    // negative accepted one; the organization's signed sums are still nested.
    let rows = vec![row(1, signed(1, -10, -10)), row(2, signed(-1, 5, 5))];
    let totals = SignedTotals::of(rows.iter().map(|row| row.counts));
    assert_eq!(
        totals,
        SignedTotals {
            accepted: 0,
            billable: -5,
            trusted_billable: -5
        }
    );
    assert!(
        totals.nested(),
        "level 1: ⊆ on signed sums before the clamp"
    );

    let screen = assemble(inputs(rows)).expect("screen");
    let clamped: Vec<UsageCounts> = screen.by_project.iter().map(|p| p.counts).collect();
    assert_eq!(clamped[0].billable, 0, "max(0, x) per field");
    assert_eq!(clamped[1].accepted, 0);
    assert_eq!(screen.counts, UsageCounts::total_of(clamped));
    assert_eq!((screen.counts.accepted, screen.counts.billable), (1, 5));
    assert!(
        screen.counts.billable > screen.counts.accepted,
        "level 2: the answer does not promise billable ⊆ accepted"
    );
}

#[test]
fn every_field_is_clamped_on_its_own() {
    let counts = MirrorCounts {
        prod_accepted: -1,
        prod_billable: 2,
        trusted_billable: -3,
        bot: 4,
        staging: -5,
        diagnostic: 6,
    };
    assert_eq!(
        counts.clamped(),
        UsageCounts {
            accepted: 0,
            billable: 2,
            trusted_billable: 0,
            bot: 4,
            staging: 0,
            diagnostic: 6
        }
    );
    let big = UsageCounts {
        accepted: i64::MAX,
        ..UsageCounts::default()
    };
    assert_eq!(big.plus(big).accepted, i64::MAX, "saturates, never wraps");
}

#[test]
fn updated_at_prefers_the_window_row_and_stale_follows_the_newest_heartbeat() {
    let now = at(8, 12);
    let fresh = Freshness::of(Some(at(8, 11)), Some(now - Duration::seconds(30)), now);
    assert_eq!(fresh.updated_at, Some(at(8, 11)));
    assert!(!fresh.stale);

    let without_row = Freshness::of(None, Some(now - Duration::minutes(2)), now);
    assert_eq!(without_row.updated_at, Some(now - Duration::minutes(2)));

    let edge = Freshness::of(Some(at(8, 11)), Some(now - MIRROR_STALE_AFTER), now);
    assert!(!edge.stale, "exactly five minutes is not older than five");
    let old = Freshness::of(
        Some(at(8, 11)),
        Some(now - MIRROR_STALE_AFTER - Duration::seconds(1)),
        now,
    );
    assert!(old.stale);

    let never = Freshness::of(None, None, now);
    assert_eq!(never.updated_at, None);
    assert!(never.stale, "no heartbeat at all is stale");
}

#[test]
fn no_window_means_no_plan_and_no_credits() {
    let mut without = inputs(vec![row(1, signed(3, 2, 1))]);
    without.window = None;
    without.plan = None;
    without.mirror_state = None;
    let screen = assemble(without).expect("screen");
    assert_eq!((screen.window, screen.plan.clone()), (None, None));
    assert_eq!(screen.credits, 0);
    assert_eq!(screen.stop_state, StopFlags::default());
    assert_eq!(
        screen.counts.accepted, 3,
        "rows of the chosen window still count"
    );
    assert_eq!(
        screen.freshness.updated_at,
        Some(at(8, 12) - Duration::seconds(20))
    );

    let mut half = inputs(Vec::new());
    half.plan = None;
    assert_eq!(assemble(half), Err(UsageScreenError::WindowPlanMismatch));
    let mut other_half = inputs(Vec::new());
    other_half.window = None;
    assert_eq!(
        assemble(other_half),
        Err(UsageScreenError::WindowPlanMismatch)
    );
}

/// Without a window the read `quota_state` row (a stopped, older mirror
/// of the last window) neither sets the flags nor `updated_at`.
#[test]
fn without_a_window_the_state_row_is_ignored() {
    let mut without = inputs(vec![row(1, signed(3, 2, 1))]);
    without.window = None;
    without.plan = None;
    without.mirror_state = Some(MirrorState {
        stop_state: vec!["stopped".into(), "trusted_stopped".into()],
        mirrored_at: at(2, 9),
    });
    let screen = assemble(without.clone()).expect("screen");
    assert_eq!(screen.stop_state, StopFlags::default());
    assert_eq!(
        screen.freshness.updated_at, without.latest_flush,
        "updated_at is the newest heartbeat"
    );
    assert!(!screen.freshness.stale);

    without.mirror_state = Some(MirrorState {
        stop_state: vec!["paused".into()],
        mirrored_at: at(2, 9),
    });
    assert!(
        assemble(without).is_ok(),
        "an ignored row is not parsed either"
    );
}

#[test]
fn window_kind_follows_the_plan_kind() {
    let paid = assemble(inputs(Vec::new())).expect("paid");
    let window = paid.window.expect("window");
    assert_eq!(window.kind, WindowKind::CalendarMonth);
    assert_eq!(window.kind.as_str(), "calendar_month");
    assert_eq!(paid.credits, 500);

    let mut trial = inputs(Vec::new());
    trial.window = Some(WindowInput {
        kind: PlanKind::Trial,
        start: at(3, 7),
        end: at(3, 7) + Duration::days(30),
        credit: 0,
    });
    let window = assemble(trial).expect("trial").window.expect("window");
    assert_eq!(window.kind.as_str(), "trial");
    assert_eq!(window.end - window.start, Duration::days(30));

    let mut internal = inputs(Vec::new());
    internal.window = Some(WindowInput {
        kind: PlanKind::Internal,
        ..paid_window()
    });
    let window = assemble(internal)
        .expect("internal")
        .window
        .expect("window");
    assert_eq!(window.kind, WindowKind::CalendarMonth);

    let mut empty = inputs(Vec::new());
    empty.window = Some(WindowInput {
        end: at(1, 0),
        ..paid_window()
    });
    assert_eq!(assemble(empty), Err(UsageScreenError::EmptyWindow));
    assert_eq!(PlanKind::parse("paid"), Some(PlanKind::Paid));
    assert_eq!(PlanKind::parse("free"), None);
}

#[test]
fn plan_points_are_percent_of_q_without_credits() {
    let plan = UsagePlan::from_terms(paid_terms());
    assert_eq!(plan.included_events, Some(1_000_000));
    assert_eq!(plan.stop_point_events, Some(1_200_000));
    assert_eq!(plan.trusted_stop_point_events, Some(1_500_000));
    assert_eq!(plan.tolerance_events, Some(20_000));
    assert_eq!(plan.staging_limit_events, Some(100_000));

    let trial = UsagePlan::from_terms(PlanTerms {
        plan_id: "trial".into(),
        name: "Trial".into(),
        stop_point_pct: Some(100),
        trusted_stop_pct: None,
        tolerance: Some(4_000),
        staging_limit: Some(10_000),
        ..paid_terms()
    });
    assert_eq!(trial.stop_point_events, Some(1_000_000));
    assert_eq!(
        trial.trusted_stop_point_events, None,
        "trial has no trusted point"
    );

    let internal = UsagePlan::from_terms(PlanTerms {
        plan_id: "internal".into(),
        name: "Internal".into(),
        included_events: None,
        stop_point_pct: None,
        trusted_stop_pct: None,
        tolerance: None,
        staging_limit: None,
    });
    assert_eq!(
        (
            internal.included_events,
            internal.stop_point_events,
            internal.tolerance_events,
            internal.trusted_stop_point_events,
            internal.staging_limit_events
        ),
        (None, None, None, None, None)
    );

    let huge = UsagePlan::from_terms(PlanTerms {
        included_events: Some(i64::MAX),
        ..paid_terms()
    });
    assert_eq!(
        huge.stop_point_events,
        Some(i64::MAX),
        "narrowed, not wrapped"
    );
}

#[test]
fn a_deleted_project_stays_in_the_window_without_a_name() {
    let mut rows = inputs(vec![
        row(3, signed(30, 30, 0)),
        row(1, signed(10, 10, 0)),
        row(2, signed(20, 20, 0)),
    ]);
    rows.labels.insert(project(1), ProjectLabel::Deleted);
    rows.labels
        .insert(project(2), ProjectLabel::Named("deleting".into()));
    let screen = assemble(rows).expect("screen");
    let ids: Vec<Uuid> = screen.by_project.iter().map(|p| p.project_id).collect();
    assert_eq!(ids, [project(1), project(2), project(3)]);
    assert_eq!(
        (
            screen.by_project[0].name.clone(),
            screen.by_project[0].deleted
        ),
        (None, true)
    );
    assert_eq!(
        (
            screen.by_project[1].name.as_deref(),
            screen.by_project[1].deleted
        ),
        (Some("deleting"), false),
        "a project in deleting.* keeps its name"
    );
    assert_eq!(
        screen.counts.accepted, 60,
        "the deleted project still counts"
    );

    assert_eq!(
        ProjectLabel::from_row("deleted", None),
        Some(ProjectLabel::Deleted)
    );
    assert_eq!(
        ProjectLabel::from_row("deleting.scheduled", Some("a".into())),
        Some(ProjectLabel::Named("a".into()))
    );
    assert_eq!(ProjectLabel::from_row("active", None), None);
}

#[test]
fn rows_without_a_project_or_twice_are_refused() {
    let mut orphan = inputs(vec![row(1, signed(1, 1, 0))]);
    orphan.labels.clear();
    assert_eq!(assemble(orphan), Err(UsageScreenError::UnknownProject));
    let twice = inputs(vec![row(1, signed(1, 1, 0)), row(1, signed(2, 2, 0))]);
    assert_eq!(assemble(twice), Err(UsageScreenError::DuplicateProject));
}

/// 100 projects live at the window start plus 100 created and deleted within
/// it fit `maxItems: 200`; a 201st row is refused, never truncated.
#[test]
fn by_project_holds_two_hundred_rows_and_refuses_more() {
    let rows: Vec<MirrorProjectRow> = (1..=200).map(|n| row(n, signed(1, 1, 0))).collect();
    let mut full = inputs(rows.clone());
    for n in 101..=200 {
        full.labels.insert(project(n), ProjectLabel::Deleted);
    }
    let screen = assemble(full).expect("200 rows");
    assert_eq!(screen.by_project.len(), BY_PROJECT_LIMIT);
    assert_eq!(screen.by_project.iter().filter(|p| p.deleted).count(), 100);
    assert_eq!(screen.counts.accepted, 200);

    let mut over = rows;
    over.push(row(201, signed(1, 1, 0)));
    assert_eq!(
        assemble(inputs(over)),
        Err(UsageScreenError::TooManyProjects)
    );
}

#[test]
fn stop_flags_come_from_the_window_row() {
    let mut stopped = inputs(Vec::new());
    stopped.mirror_state = Some(MirrorState {
        stop_state: vec!["stopped".into(), "staging_stopped".into()],
        mirrored_at: at(8, 11),
    });
    assert_eq!(
        assemble(stopped).expect("screen").stop_state,
        StopFlags {
            stopped: true,
            trusted_stopped: false,
            staging_stopped: true
        }
    );
    let mut drift = inputs(Vec::new());
    drift.mirror_state = Some(MirrorState {
        stop_state: vec!["paused".into()],
        mirrored_at: at(8, 11),
    });
    assert_eq!(assemble(drift), Err(UsageScreenError::UnknownStopFlag));
}

#[test]
fn sealed_is_the_clamped_ledger_total_with_its_cursor() {
    let mut negative = inputs(Vec::new());
    negative.ledger = LedgerTotal {
        sealed_until: None,
        billable_units: -4,
    };
    assert_eq!(
        assemble(negative).expect("screen").sealed,
        SealedUsage {
            until: None,
            billable: 0
        }
    );
    let mut sealed = inputs(Vec::new());
    sealed.ledger.billable_units = crate::window_billable_units(
        [40, 2],
        [crate::WindowAdjustment {
            units: 3,
            kind: "late",
            env_kind: "production",
            bill_class: "billable",
        }],
    );
    assert_eq!(
        assemble(sealed).expect("screen").sealed,
        SealedUsage {
            until: Some(at(8, 10)),
            billable: 45
        }
    );
}

/// «Окна нет» (m3-04): the last window counts while it overlaps the current
/// calendar month UTC, else the counters are zeros.
#[test]
fn without_a_window_the_last_window_counts_while_it_overlaps_this_month() {
    let now = at(8, 12);
    let december = at(1, 0);
    // A paid month that ended mid-month (canceled): the same month.
    assert_eq!(
        windowless_mirror_start(Some(december), false, now),
        Some(december)
    );
    // A paid window of the previous month ends exactly at this month's start.
    let november = Utc.with_ymd_and_hms(2026, 11, 1, 0, 0, 0).unwrap();
    assert_eq!(windowless_mirror_start(Some(november), false, now), None);
    // An expired trial that started last month and ended in this one.
    let trial = Utc.with_ymd_and_hms(2026, 11, 5, 9, 0, 0).unwrap();
    assert_eq!(windowless_mirror_start(Some(trial), true, now), Some(trial));
    // The same trial no longer overlaps once the month has turned again.
    let next = Utc.with_ymd_and_hms(2027, 1, 3, 0, 0, 0).unwrap();
    assert_eq!(windowless_mirror_start(Some(trial), true, next), None);
    // A trial ending exactly at the month start does not overlap it.
    let edge = Utc.with_ymd_and_hms(2026, 11, 1, 0, 0, 0).unwrap();
    assert_eq!(windowless_mirror_start(Some(edge), true, now), None);
    assert_eq!(windowless_mirror_start(None, false, now), None);
}
