//! Goal series (3-10 S3) where no golden fixture reaches: a foreign
//! timezone (report dates, conversion null) and a compared goal.

use super::*;
use crate::goals::{GoalDimKey, GoalSide};
use crate::period::Period;
use crate::report_tz_goals::ReportDayEvents;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use metrilark_ingestion::time::TimezoneHistory;
use metrilark_metrics::{BillClass, DayTotals, DeviceType, SourceClass};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn date(d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, d).expect("date")
}

fn at(d: u32, h: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, d, h, 0, 0).unwrap()
}

fn home_goal() -> GoalDimKey {
    GoalDimKey {
        dimension: "path",
        value: "/".to_owned(),
        source_class: "public_browser",
        pageview: true,
        trusted_server: false,
    }
}

fn home_view(day: u32, visitor: u64) -> ReportDayEvents {
    ReportDayEvents {
        report_date: date(day),
        source_class: SourceClass::PublicBrowser,
        name: "pageview".to_owned(),
        path: "/".to_owned(),
        visitor_id: Some(visitor),
        device_type: DeviceType::Desktop,
        bill_class: BillClass::Billable,
        events: 1,
    }
}

fn goal(events: u64, converted: u64) -> GoalSide {
    GoalSide {
        goal_events: events,
        converted_visitor_days: converted,
        unavailable: false,
    }
}

fn series(
    metric: &str,
    bounds: DayBounds<'_>,
    current: (&SideReadings, &GoalReadings),
    previous: Option<(&SideReadings, &GoalReadings)>,
    matches_project_timezone: bool,
) -> Value {
    let span = Period {
        from: date(10),
        to: date(11),
    };
    let now = at(13, 0);
    let grid = series_grid(span, SeriesInterval::Day, bounds, now).expect("grid");
    let shift = previous.map(|_| PairedShift {
        period_days: 2,
        until: None,
    });
    let windows = point_windows(&grid, bounds, now, shift).expect("windows");
    let values = point_values(&windows, &[], current.0, previous.map(|p| p.0));
    let values = with_goals(values, &windows, false, current.1, previous.map(|p| p.1));
    let comparison = if previous.is_some() {
        SeriesComparison::Previous
    } else {
        SeriesComparison::None
    };
    assemble_timeseries(
        metric,
        SeriesInterval::Day,
        &values,
        comparison,
        matches_project_timezone,
    )
}

#[test]
fn foreign_goal_counts_by_report_date_and_its_conversion_is_null() {
    let groups = [home_view(10, 1), home_view(11, 1), home_view(11, 2)];
    let readings = report_date_goals(&groups, &home_goal());
    assert_eq!(
        readings,
        GoalReadings::Dates(BTreeMap::from([
            (date(10), goal(1, 1)),
            (date(11), goal(2, 2))
        ]))
    );
    let kyiv: Tz = "Europe/Kyiv".parse().expect("tz");
    let none = SideReadings::Buckets(Vec::new());
    let events = series(
        "goal_events",
        DayBounds::Local(kyiv),
        (&none, &readings),
        None,
        false,
    );
    let values: Vec<&Value> = events["points"]
        .as_array()
        .expect("points")
        .iter()
        .map(|p| &p["value"])
        .collect();
    assert_eq!(values, [&json!(1), &json!(2)]);
    let conversion = series(
        "conversion_rate",
        DayBounds::Local(kyiv),
        (&none, &readings),
        None,
        false,
    );
    let point = &conversion["points"][1];
    assert!(point["value"].is_null(), "{point}");
    assert_eq!(point["reason"], "timezone_differs_from_project");
    assert!(point.get("numerator").is_none(), "{point}");
}

#[test]
fn compared_goal_points_carry_the_paired_days_goal_and_visitors() {
    let history = TimezoneHistory::from_switches(chrono_tz::UTC, []);
    let visitors = |pairs: &[(u32, u64)]| {
        SideReadings::Days(
            pairs
                .iter()
                .map(|(d, v)| {
                    (
                        date(*d),
                        DayTotals {
                            visitors: *v,
                            ..DayTotals::default()
                        },
                    )
                })
                .collect(),
        )
    };
    let current = visitors(&[(10, 4), (11, 2)]);
    let previous = visitors(&[(8, 2)]);
    let current_goal = GoalReadings::Dates(BTreeMap::from([(date(10), goal(3, 2))]));
    let previous_goal = GoalReadings::Dates(BTreeMap::from([(date(8), goal(1, 1))]));
    let conversion = series(
        "conversion_rate",
        DayBounds::project(&history),
        (&current, &current_goal),
        Some((&previous, &previous_goal)),
        true,
    );
    let point = &conversion["points"][0];
    assert_eq!(
        (&point["value"], &point["numerator"], &point["denominator"]),
        (&json!(0.5), &json!(2), &json!(4)),
        "{point}"
    );
    assert_eq!(
        (
            &point["previous"],
            &point["previous_numerator"],
            &point["previous_denominator"]
        ),
        (&json!(0.5), &json!(1), &json!(2)),
        "{point}"
    );
    // 11.11 pairs with 09.11: no goal either side, the paired 0/0.
    let second = &conversion["points"][1];
    assert_eq!(second["value"], json!(0.0), "{second}");
    assert_eq!(second["previous_reason"], "no_denominator", "{second}");
    let events = series(
        "goal_events",
        DayBounds::project(&history),
        (&current, &current_goal),
        Some((&previous, &previous_goal)),
        true,
    );
    assert_eq!(
        (
            &events["points"][0]["value"],
            &events["points"][0]["previous"]
        ),
        (&json!(3), &json!(1))
    );
}
