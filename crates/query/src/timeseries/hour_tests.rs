//! Hourly series (3-10 S2/S3 review): the grid over DST and a skipped
//! date, paired last hours, hours before the timezone floor (M1), foreign
//! hourly goal events over two analytic days and an hourly server goal.

use super::*;
use crate::gaps::Interval;
use crate::goals::{GoalDimKey, GoalSide};
use crate::golden_harness::{raw, raw_server};
use crate::period::Period;
use crate::request::{ReportQuery, ReportRequest, validate_report_query};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use metrilark_ingestion::time::TimezoneHistory;
use metrilark_metrics::RawEvent;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn date(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).expect("date")
}

fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
}

fn zone(name: &str) -> Tz {
    name.parse().expect("zone")
}

fn hours(history: &TimezoneHistory, from: NaiveDate, to: NaiveDate) -> Vec<GridPoint> {
    series_grid(
        Period { from, to },
        SeriesInterval::Hour,
        DayBounds::project(history),
        at(2027, 1, 1, 0, 0),
    )
    .expect("grid")
}

#[test]
fn hour_grid_follows_dst_and_pairs_the_last_hour_to_the_paired_days_end() {
    let kyiv = TimezoneHistory::from_switches(zone("Europe/Kyiv"), []);
    let bounds = DayBounds::project(&kyiv);
    // 25.10.2026: clocks back, 25 hours; 29.03.2026: forward, 23 hours.
    let long = hours(&kyiv, date(2026, 10, 25), date(2026, 10, 25));
    assert_eq!(long.len(), 25);
    assert_eq!(long[24].end, at(2026, 10, 25, 22, 0));
    let short = hours(&kyiv, date(2026, 3, 29), date(2026, 3, 29));
    assert_eq!(short.len(), 23);
    // The 25th hour has no elapsed match in the 24-hour 24.10: zero length
    // at its end; the 24th ends there too.
    let paired = long[24].paired(1, bounds).expect("paired");
    assert_eq!(
        (paired.start, paired.end),
        (at(2026, 10, 24, 21, 0), at(2026, 10, 24, 21, 0))
    );
    let paired = long[23].paired(1, bounds).expect("paired");
    assert_eq!(
        (paired.start, paired.end),
        (at(2026, 10, 24, 20, 0), at(2026, 10, 24, 21, 0))
    );
    // The last of 23 hours runs to the end of the 24-hour 28.03: two hours.
    let paired = short[22].paired(1, bounds).expect("paired");
    assert_eq!(
        (paired.start, paired.end),
        (at(2026, 3, 28, 20, 0), at(2026, 3, 28, 22, 0))
    );
    assert_eq!(
        short[21].paired(1, bounds).expect("paired").end,
        at(2026, 3, 28, 20, 0)
    );
}

#[test]
fn hour_grid_gives_a_skipped_date_one_zero_length_point() {
    // Pago Pago → Kiritimati at 12.11 10:00Z: 12.11 never begins.
    let history = TimezoneHistory::from_switches(
        zone("Pacific/Kiritimati"),
        [(zone("Pacific/Pago_Pago"), at(2026, 11, 12, 10, 0))],
    );
    let grid = hours(&history, date(2026, 11, 12), date(2026, 11, 13));
    assert_eq!(grid[0].first_day, date(2026, 11, 12));
    assert_eq!(
        (grid[0].start, grid[0].end),
        (at(2026, 11, 12, 10, 0), at(2026, 11, 12, 10, 0))
    );
    assert_eq!(grid[1].first_day, date(2026, 11, 13));
    assert_eq!(grid[1].start, at(2026, 11, 12, 10, 0));
    assert_eq!(grid.len(), 25);
}

/// UTC → New York at 12.11 00:00Z, materialized (review S1 M1 / S2 M1).
fn new_york_after_switch() -> TimezoneHistory {
    TimezoneHistory::from_control_plane(
        zone("America/New_York"),
        Some(date(2026, 11, 12)),
        Some(at(2026, 11, 12, 0, 0)),
        None,
    )
}

fn request(from: &str, to: &str, timezone: Option<&str>, project: &str) -> ReportRequest {
    validate_report_query(ReportQuery {
        from,
        to,
        timezone,
        compare: None,
        project_timezone: project,
        now: at(2026, 11, 20, 12, 0),
    })
    .expect("valid query")
}

fn visit(visitor: u64, accepted: DateTime<Utc>) -> RawEvent {
    raw(
        Some(visitor),
        "pageview",
        accepted,
        accepted,
        "/",
        &format!("e{visitor}{accepted}"),
    )
}

/// Points of a series over fixture events by analytic date, folded as the
/// handler folds raw days.
fn build(setup: &SeriesSetup<'_>, days: &BTreeMap<NaiveDate, Vec<RawEvent>>) -> Value {
    let plan = setup.plan(None, &BTreeMap::new()).expect("plan");
    let windows = plan.fold_windows(SideKind::Current);
    let folds = days
        .iter()
        .map(|(date, events)| {
            let day_windows = windows.get(date).map_or(&[][..], Vec::as_slice);
            (
                *date,
                fold_raw_day(events.clone(), day_windows, setup.fold_goal()),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let goals = SeriesGoals {
        current: setup.goal_readings(&folds),
        previous: None,
    };
    let current = setup.readings(&plan, SideKind::Current, folds);
    setup
        .build(&plan, &[], &current, None, &goals, setup.req.now)
        .timeseries
}

fn values(series: &Value) -> Vec<u64> {
    series["points"]
        .as_array()
        .expect("points")
        .iter()
        .map(|p| p["value"].as_u64().unwrap_or(0))
        .collect()
}

#[test]
fn hours_before_the_floor_take_their_days_data_by_analytic_date() {
    let history = new_york_after_switch();
    let req = request("2026-11-10", "2026-11-11", None, "America/New_York");
    let days = BTreeMap::from([
        (
            date(2026, 11, 10),
            vec![
                visit(1, at(2026, 11, 10, 9, 0)),
                visit(2, at(2026, 11, 10, 9, 5)),
            ],
        ),
        (
            date(2026, 11, 11),
            // 10.11 23:30Z with the stored date 11.11 (an old zone east of
            // UTC) lies in the estimated 10.11 [10.11 00Z, 11.11 00Z): the
            // estimate keeps the old zone's offset at the floor, UTC here.
            vec![
                RawEvent {
                    analytic_date: date(2026, 11, 11),
                    ..visit(1, at(2026, 11, 10, 23, 30))
                },
                visit(3, at(2026, 11, 11, 8, 0)),
                visit(4, at(2026, 11, 11, 23, 30)),
            ],
        ),
    ]);
    let setup_for = |metric, interval| SeriesSetup {
        req: &req,
        metric,
        interval,
        project_days: ProjectDays::new(
            &history,
            Some((date(2026, 11, 12), at(2026, 11, 12, 0, 0))),
        ),
        first_analytic_date: None,
        agg_floor: None,
        raw_floor: None,
        force_raw: false,
        goal: None,
    };
    let daily = values(&build(&setup_for("visits", SeriesInterval::Day), &days));
    assert_eq!(daily, [2, 3]);
    let hourly = values(&build(&setup_for("visits", SeriesInterval::Hour), &days));
    // 10.11 and 11.11 are estimated as 24 hours each, the last one ending
    // at the floor's start.
    assert_eq!(hourly.len(), 24 + 24);
    assert_eq!(
        hourly[..24].iter().sum::<u64>(),
        2,
        "10.11 not polluted: {hourly:?}"
    );
    assert_eq!(
        hourly[24..].iter().sum::<u64>(),
        3,
        "11.11 sums to its KPI: {hourly:?}"
    );
    assert_eq!(
        hourly[24], 1,
        "10.11 23:30Z clamped into 11.11's first hour"
    );
    let visitors = values(&build(&setup_for("visitors", SeriesInterval::Hour), &days));
    assert_eq!(visitors[..24].iter().sum::<u64>(), 2);
    assert_eq!(
        visitors[24], 1,
        "visitor 1 at 10.11 23:30Z in 11.11's first hour"
    );
}

fn goal_key(trusted_server: bool) -> GoalDimKey {
    GoalDimKey {
        dimension: "name",
        value: "signup".to_owned(),
        source_class: if trusted_server {
            "trusted_server"
        } else {
            "public_browser"
        },
        pageview: false,
        trusted_server,
    }
}

#[test]
fn foreign_hourly_goal_events_add_up_over_two_analytic_days() {
    // Project Asia/Kolkata (+05:30): its day 11.11 ends at 11.11 18:30Z,
    // inside the UTC hour 18:00–19:00 of the report.
    let history = TimezoneHistory::from_switches(zone("Asia/Kolkata"), []);
    let req = request("2026-11-11", "2026-11-11", Some("UTC"), "Asia/Kolkata");
    let key = goal_key(true);
    let server = |minute, analytic: NaiveDate| {
        let mut event = raw_server(
            "signup",
            at(2026, 11, 11, 18, minute),
            &format!("s{minute}"),
        );
        event.analytic_date = analytic;
        event
    };
    let days = BTreeMap::from([
        (date(2026, 11, 11), vec![server(10, date(2026, 11, 11))]),
        (date(2026, 11, 12), vec![server(40, date(2026, 11, 12))]),
    ]);
    let setup = SeriesSetup {
        req: &req,
        metric: "goal_events",
        interval: SeriesInterval::Hour,
        project_days: ProjectDays::new(&history, None),
        first_analytic_date: None,
        agg_floor: None,
        raw_floor: None,
        force_raw: false,
        goal: Some(&key),
    };
    assert!(setup.raw_path(), "hourly goal events read raw");
    let series = build(&setup, &days);
    assert_eq!(series["points"][18]["value"], json!(2), "{series}");
}

#[test]
fn foreign_conversion_reads_nothing_raw() {
    let history = TimezoneHistory::from_switches(zone("Asia/Kolkata"), []);
    let req = request("2026-11-11", "2026-11-11", Some("UTC"), "Asia/Kolkata");
    let key = goal_key(false);
    for interval in [SeriesInterval::Hour, SeriesInterval::Day] {
        let setup = SeriesSetup {
            req: &req,
            metric: "conversion_rate",
            interval,
            project_days: ProjectDays::new(&history, None),
            first_analytic_date: None,
            agg_floor: None,
            raw_floor: Some(date(2026, 11, 15)),
            force_raw: false,
            goal: Some(&key),
        };
        assert!(
            !setup.raw_path(),
            "{interval:?}: no raw_not_retained, no budget"
        );
        let series = build(&setup, &BTreeMap::new());
        assert_eq!(
            series["points"][0]["reason"],
            "timezone_differs_from_project"
        );
    }
}

#[test]
fn hourly_server_goal_conversion_is_null_every_hour() {
    let history = TimezoneHistory::from_switches(zone("Etc/UTC"), []);
    let req = request("2026-11-11", "2026-11-11", None, "Etc/UTC");
    let key = goal_key(true);
    let days = BTreeMap::from([(
        date(2026, 11, 11),
        vec![
            visit(1, at(2026, 11, 11, 9, 0)),
            raw_server("signup", at(2026, 11, 11, 9, 10), "s1"),
        ],
    )]);
    let setup = SeriesSetup {
        req: &req,
        metric: "conversion_rate",
        interval: SeriesInterval::Hour,
        project_days: ProjectDays::new(&history, None),
        first_analytic_date: None,
        agg_floor: None,
        raw_floor: None,
        force_raw: false,
        goal: Some(&key),
    };
    let series = build(&setup, &days);
    assert_eq!(series["basis"], "hourly_unique");
    for point in series["points"].as_array().expect("points") {
        assert!(point["value"].is_null(), "{point}");
        assert_eq!(point["reason"], "no_visitor_identity", "{point}");
        assert!(point.get("numerator").is_none(), "{point}");
    }
    let goal = GoalReadings::Windows(BTreeMap::from([(
        (at(2026, 11, 11, 9, 0), at(2026, 11, 11, 10, 0)),
        GoalSide {
            goal_events: 1,
            converted_visitor_days: 0,
            unavailable: false,
        },
    )]));
    let nine = Interval {
        start: at(2026, 11, 11, 9, 0),
        end: at(2026, 11, 11, 10, 0),
    };
    assert_eq!(
        goal.side((date(2026, 11, 11), date(2026, 11, 12)), nine)
            .goal_events,
        1
    );
}
