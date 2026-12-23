//! Series over the compact control-plane timezone floor (review 3-10 S1
//! M1) and the boundary cases of the card: a skipped date, a local
//! midnight inside a DST gap, `report_class` of a paired «today».

use super::*;
use crate::compare::CompareMode;
use crate::gaps::Interval;
use crate::period::Period;
use crate::request::{ReportQuery, ReportRequest, validate_report_query};
use crate::routing::{DayPlan, DaySource, PeriodPlan};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use metrilark_ingestion::time::TimezoneHistory;
use std::collections::BTreeMap;

fn date(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).expect("date")
}

fn at(y: i32, m: u32, d: u32, h: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, 0, 0)
        .single()
        .expect("instant")
}

fn zone(name: &str) -> Tz {
    name.parse().expect("zone")
}

/// UTC → America/New_York at 12.11 00:00Z, after materialization: the
/// control plane keeps only New York and the floor (review example).
fn new_york_after_switch() -> TimezoneHistory {
    TimezoneHistory::from_control_plane(
        zone("America/New_York"),
        Some(date(2026, 11, 12)),
        Some(at(2026, 11, 12, 0)),
        None,
    )
}

fn floor() -> Option<(NaiveDate, DateTime<Utc>)> {
    Some((date(2026, 11, 12), at(2026, 11, 12, 0)))
}

fn request(from: &str, to: &str, compare: Option<&str>, now: DateTime<Utc>) -> ReportRequest {
    validate_report_query(ReportQuery {
        from,
        to,
        timezone: None,
        compare,
        project_timezone: "America/New_York",
        now,
    })
    .expect("valid query")
}

fn setup<'a>(req: &'a ReportRequest, history: &'a TimezoneHistory) -> SeriesSetup<'a> {
    SeriesSetup {
        req,
        metric: "pageviews",
        interval: SeriesInterval::Day,
        project_days: ProjectDays::new(history, floor()),
        first_analytic_date: None,
        agg_floor: None,
        raw_floor: None,
        force_raw: false,
        goal: None,
    }
}

fn days_of(totals: &[(NaiveDate, u64)]) -> SideReadings {
    SideReadings::Days(
        totals
            .iter()
            .map(|(day, pageviews)| {
                (
                    *day,
                    metrilark_metrics::DayTotals {
                        pageviews: *pageviews,
                        ..Default::default()
                    },
                )
            })
            .collect(),
    )
}

#[test]
fn month_across_the_compact_floor_is_built_by_analytic_dates() {
    let history = new_york_after_switch();
    let now = at(2026, 11, 20, 15);
    let req = request("2026-11-01", "2026-11-30", None, now);
    let setup = setup(&req, &history);
    let plan = setup.plan(None, &BTreeMap::new()).expect("plan, not a 500");
    assert_eq!(plan.current.reads.len(), 20, "11-01 … 11-20 read by date");
    assert!(
        plan.current
            .reads
            .iter()
            .filter(|(day, _)| *day < date(2026, 11, 20))
            .all(|(_, read)| *read == DayRead::Raw { cut: None }),
        "pre-floor days are complete past days"
    );
    let readings = days_of(&[(date(2026, 11, 5), 3), (date(2026, 11, 12), 2)]);
    let built = setup.build(&plan, &[], &readings, None, &SeriesGoals::default(), now);
    let points = built.timeseries["points"].as_array().expect("points");
    assert_eq!(points.len(), 20);
    assert_eq!(points[4]["value"], 3, "11-05 by its analytic date");
    assert_eq!(points[11]["value"], 2);
    // Pre-floor boundaries keep the old zone's offset at the floor (UTC),
    // the last one ending at the floor's start; from the floor on they are
    // exact (29-hour 12.11).
    assert_eq!(points[0]["start"], "2026-11-01T00:00:00Z");
    assert_eq!(points[10]["end"], "2026-11-12T00:00:00Z");
    assert_eq!(points[11]["start"], "2026-11-12T00:00:00Z");
    assert_eq!(points[11]["end"], "2026-11-13T05:00:00Z");
}

#[test]
fn paired_today_before_the_floor_goes_to_errors_not_silence() {
    let history = new_york_after_switch();
    let now = at(2026, 11, 20, 15);
    let req = request("2026-11-01", "2026-11-30", Some("previous_period"), now);
    let setup = setup(&req, &history);
    let previous = setup.previous_period().expect("previous period");
    assert!(previous.until.is_some());
    assert!(
        !setup.reads_paired_today(Some(&previous)),
        "refused side is not read"
    );
    let plan = setup.plan(Some(previous), &BTreeMap::new()).expect("plan");
    let PreviousSide::Refused(error) = &plan.previous else {
        panic!("comparison refused: {:?}", plan.previous);
    };
    assert_eq!(error["code"], "history_not_retained");
    assert_eq!(error["block"], "comparison");
    let built = setup.build(
        &plan,
        &[],
        &days_of(&[]),
        None,
        &SeriesGoals::default(),
        now,
    );
    assert!(built.comparison.is_none());
    assert_eq!(built.compare_error.as_ref(), Some(error));
    assert!(built.timeseries["points"][0].get("previous").is_none());
}

#[test]
fn closed_comparison_whose_paired_side_is_before_the_floor_is_read() {
    // 13.11–17.11 vs 08.11–12.11, no today in the period: the paired days
    // are read by date, 12.11 exactly from the floor.
    let history = new_york_after_switch();
    let now = at(2026, 11, 25, 15);
    let req = request("2026-11-13", "2026-11-17", Some("previous_period"), now);
    let setup = setup(&req, &history);
    let previous = setup.previous_period().expect("previous period");
    assert_eq!(previous.until, None);
    assert!(!setup.reads_paired_today(Some(&previous)));
    let plan = setup.plan(Some(previous), &BTreeMap::new()).expect("plan");
    let side = plan.previous_side().expect("previous side read");
    let dates: Vec<NaiveDate> = side.reads.iter().map(|(day, _)| *day).collect();
    assert_eq!(dates.first(), Some(&date(2026, 11, 8)));
    assert_eq!(dates.last(), Some(&date(2026, 11, 12)));
    assert!(
        side.reads
            .iter()
            .all(|(_, read)| *read == DayRead::Raw { cut: None })
    );
    let previous_readings = days_of(&[(date(2026, 11, 9), 4)]);
    let built = setup.build(
        &plan,
        &[],
        &days_of(&[(date(2026, 11, 14), 1)]),
        Some(&previous_readings),
        &SeriesGoals::default(),
        now,
    );
    assert_eq!(
        built.timeseries["points"][1]["previous"], 4,
        "14.11 ↔ 09.11"
    );
    assert_eq!(built.comparison.expect("echo")["from"], "2026-11-08");
}

#[test]
fn freshness_of_a_pre_floor_period_closes_at_its_widest_end() {
    let history = new_york_after_switch();
    let now = at(2026, 11, 25, 15);
    let req = request("2026-11-01", "2026-11-05", None, now);
    let setup = setup(&req, &history);
    let plan = setup.plan(None, &BTreeMap::new()).expect("plan");
    let build = |processed_until| {
        setup
            .build(
                &plan,
                &[],
                &days_of(&[]),
                None,
                &SeriesGoals::default(),
                processed_until,
            )
            .freshness
            .is_complete
    };
    assert!(build(at(2026, 11, 12, 0)), "past the floor: closed");
    assert!(!build(at(2026, 11, 6, 5)), "before the widest end: open");
}

#[test]
fn foreign_series_keeps_pre_floor_margin_days() {
    // A Kyiv report over New York pre-floor days reads the ±2-day margin
    // by the widest windows: no boundary is needed exactly.
    let history = new_york_after_switch();
    let days = ProjectDays::new(&history, floor());
    let plan = PeriodPlan {
        days: (1..=7)
            .map(|d| DayPlan {
                date: date(2026, 11, d),
                source: DaySource::Raw,
            })
            .collect(),
        legacy_metrics_v_days: Vec::new(),
    };
    let span = Interval {
        start: at(2026, 11, 2, 22),
        end: at(2026, 11, 5, 22),
    };
    let reads = side_reads(&plan, days, span, false, false).expect("reads");
    let dates: Vec<u32> = reads
        .iter()
        .map(|(day, _)| chrono::Datelike::day(day))
        .collect();
    // 07.11 starts no earlier than 06.11 03:00Z (New York midnight − 26 h),
    // after the span: it cannot hold any of its events.
    assert_eq!(dates, [1, 2, 3, 4, 5, 6]);
    assert!(
        reads
            .iter()
            .all(|(_, read)| *read == DayRead::Raw { cut: None })
    );
}

#[test]
fn eastward_jump_skips_a_date_as_a_zero_length_point() {
    // Pago Pago (−11) → Kiritimati (+14) at 11.11 23:00 local
    // (12.11 10:00Z): it is 13.11 00:00 in Kiritimati, 12.11 never begins.
    let history = TimezoneHistory::from_switches(
        zone("Pacific/Kiritimati"),
        [(zone("Pacific/Pago_Pago"), at(2026, 11, 12, 10))],
    );
    let grid = series_grid(
        Period {
            from: date(2026, 11, 11),
            to: date(2026, 11, 13),
        },
        SeriesInterval::Day,
        DayBounds::project(&history),
        at(2026, 11, 14, 0),
    )
    .expect("grid");
    assert_eq!(grid.len(), 3);
    assert_eq!(grid[1].first_day, date(2026, 11, 12));
    assert_eq!(grid[1].start, at(2026, 11, 12, 10));
    assert_eq!(grid[1].end, grid[1].start, "zero length");
    assert!(!grid[1].incomplete);
    assert_eq!(grid[0].end, grid[1].start);
    assert_eq!(grid[2].start, grid[1].end);
}

#[test]
fn foreign_local_midnight_inside_a_dst_gap_starts_at_the_first_valid_instant() {
    // America/Santiago springs 00:00 → 01:00 on 06.09.2026: that local day
    // begins at 01:00 −03 (04:00Z) and lasts 23 hours.
    let grid = series_grid(
        Period {
            from: date(2026, 9, 5),
            to: date(2026, 9, 6),
        },
        SeriesInterval::Day,
        DayBounds::Local(zone("America/Santiago")),
        at(2026, 9, 10, 0),
    )
    .expect("grid");
    assert_eq!(grid[0].start, at(2026, 9, 5, 4));
    assert_eq!(grid[1].start, at(2026, 9, 6, 4));
    assert_eq!(grid[0].end - grid[0].start, Duration::hours(24));
    assert_eq!(grid[1].end, at(2026, 9, 7, 3));
    assert_eq!(grid[1].end - grid[1].start, Duration::hours(23));
}

#[test]
fn compared_today_reads_the_paired_day_raw() {
    let history = TimezoneHistory::from_switches(zone("America/New_York"), []);
    let now = at(2026, 11, 20, 15);
    let today = request("2026-11-20", "2026-11-20", Some("previous_period"), now);
    let past = request("2026-11-18", "2026-11-18", Some("previous_period"), now);
    for (req, raw) in [(&today, true), (&past, false)] {
        let setup = SeriesSetup {
            project_days: ProjectDays::new(&history, None),
            ..setup(req, &history)
        };
        assert_eq!(req.compare, CompareMode::PreviousPeriod);
        assert_eq!(
            setup.reads_paired_today(setup.previous_period().as_ref()),
            raw,
            "{:?}",
            req.period
        );
    }
}
