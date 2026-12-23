use super::*;
use axum::response::IntoResponse;
use chrono::TimeZone;

/// Every report that reads gaps here (S10c).
const REPORTS: [&str; 5] = [
    "getTimeseriesReport",
    "getOverviewReport",
    "getBreakdownReport",
    "getGoalsReport",
    "getFunnelReport",
];

fn scope(report: &'static str) -> GapScope {
    GapScope {
        report,
        org: uuid::Uuid::nil(),
        project: uuid::Uuid::nil(),
        environment: uuid::Uuid::nil(),
    }
}

fn at(hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 10, hour, 0, 0)
        .single()
        .expect("valid instant")
}

fn row(from: u32, to: u32, reason: &str) -> DataGapRow {
    DataGapRow {
        from_ts: at(from),
        to_ts: at(to),
        reason: reason.into(),
    }
}

fn interval(start: u32, end: u32) -> Interval {
    Interval {
        start: at(start),
        end: at(end),
    }
}

/// S10c: a gap reason from a newer build fails every report closed, as
/// realtime does (S6-8), instead of showing its interval.
#[test]
fn an_unknown_gap_reason_refuses_every_report() {
    for report in REPORTS {
        let rows = vec![
            row(1, 2, "journal_new_epoch"),
            row(2, 3, "from_a_newer_build"),
        ];
        let error = merged_gaps(scope(report), rows).expect_err("fails closed");
        assert_eq!(
            error.into_response().status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "{report}"
        );
    }
}

/// Touching gaps of one reason merge; another reason stays apart.
#[test]
fn known_gaps_merge_by_reason() {
    let rows = vec![
        row(1, 2, "journal_new_epoch"),
        row(2, 4, "journal_new_epoch"),
        row(3, 5, "restore_backup_older_than_replay"),
    ];
    let merged = merged_gaps(scope("getOverviewReport"), rows).expect("known reasons");
    assert_eq!(
        merged,
        vec![
            (at(1), at(4), GapReason::JournalNewEpoch),
            (at(3), at(5), GapReason::RestoreBackupOlderThanReplay),
        ]
    );
}

/// Overview, breakdown and goals read around both sides; the funnel (no
/// comparison) around its current side only.
#[test]
fn the_hull_spans_both_sides_or_the_current_one() {
    let current = interval(12, 18);
    assert_eq!(gap_hull(current, None), current);
    assert_eq!(
        gap_hull(current, Some(interval(2, 8))),
        interval(2, 18),
        "an earlier comparison widens the start"
    );
    assert_eq!(
        gap_hull(current, Some(interval(14, 20))),
        interval(12, 20),
        "an overlapping one widens the end"
    );
}
