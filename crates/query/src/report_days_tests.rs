//! Day boundaries of overview, breakdown and goals (`ReportDays`): a zone
//! change inside a period, the compact timezone floor, DST and the paired
//! day cut by `until`.

use crate::compare::{CompareMode, PreviousPeriod};
use crate::period::Period;
use crate::report_days::ReportDays;
use crate::request::ReportRequest;
use crate::routing::matching_day_cut;
use crate::timeseries::DayBounds;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use metrilark_ingestion::time::TimezoneHistory;

fn date(month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, month, day).expect("date")
}

fn at(month: u32, day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, month, day, hour, minute, 0)
        .single()
        .expect("instant")
}

fn zone(name: &str) -> Tz {
    name.parse().expect("zone")
}

fn day(month: u32, d: u32) -> Period {
    Period {
        from: date(month, d),
        to: date(month, d),
    }
}

fn request(zone_name: &'static str, matches: bool, now: DateTime<Utc>) -> ReportRequest {
    ReportRequest {
        period: day(11, 13),
        report_timezone: zone_name,
        report_tz: zone(zone_name),
        matches_project_timezone: matches,
        compare: CompareMode::PreviousPeriod,
        now,
    }
}

/// Golden 40: UTC → America/New_York at 12.11 00Z, before materialization.
fn utc_to_new_york() -> TimezoneHistory {
    TimezoneHistory::from_switches(zone("America/New_York"), [(zone("UTC"), at(11, 12, 0, 0))])
}

/// The same project after the control plane materialized the switch: the
/// old zone is gone, the floor is 12.11 starting at 12.11 00Z.
fn utc_to_new_york_floored() -> ReportDays {
    let history = TimezoneHistory::from_control_plane(
        zone("America/New_York"),
        Some(date(11, 12)),
        Some(at(11, 12, 0, 0)),
        None,
    );
    ReportDays::new(
        &request("America/New_York", true, at(11, 13, 10, 0)),
        history,
        Some((date(11, 12), at(11, 12, 0, 0))),
    )
}

#[test]
fn zone_change_inside_the_period_gives_the_long_day_of_the_history() {
    let history = utc_to_new_york();
    let days = ReportDays::new(
        &request("America/New_York", true, at(11, 13, 10, 0)),
        history,
        None,
    );
    let bounds = days.bounds();
    let now = at(11, 20, 0, 0);
    let long = bounds
        .actual_interval(day(11, 12), None, now)
        .expect("interval");
    assert_eq!(
        (long.start, long.end),
        (at(11, 12, 0, 0), at(11, 13, 5, 0)),
        "29 h"
    );
    let span = Period {
        from: date(11, 11),
        to: date(11, 13),
    };
    let whole = bounds.actual_interval(span, None, now).expect("interval");
    assert_eq!(
        (whole.start, whole.end),
        (at(11, 11, 0, 0), at(11, 14, 5, 0)),
        "old midnight to new midnight"
    );
    // 12.11 02Z is the switch day by the history, 11.11 by the new zone.
    let cut = bounds.day_cut(date(11, 12), None, at(11, 12, 2, 0));
    assert!(cut.partial);
    assert_eq!(cut.cut, Some(at(11, 12, 2, 0)));
    assert!(!bounds.day_cut(date(11, 11), None, at(11, 12, 2, 0)).partial);
}

/// Golden 40 report 5: now 13.11 10Z, 13.11 started 05Z, so the paired
/// 12.11 (starting 00Z) is cut at 05Z, not at 10Z of a New York midnight.
#[test]
fn paired_day_is_cut_by_elapsed_time_on_history_boundaries() {
    let days = utc_to_new_york_floored();
    let bounds = days.bounds();
    let now = at(11, 13, 10, 0);
    let previous = bounds
        .previous_period(day(11, 13), now, Some(date(11, 1)))
        .expect("previous");
    assert_eq!(previous.period, day(11, 12));
    assert_eq!(previous.until, Some(at(11, 12, 5, 0)));
    let interval = bounds
        .comparison_interval(Some(&previous), now)
        .expect("interval");
    assert_eq!(
        (interval.start, interval.end),
        (at(11, 12, 0, 0), at(11, 12, 5, 0))
    );
    let cut = bounds.day_cut(date(11, 12), previous.until, now);
    assert!(cut.partial, "the paired day is incomplete");
    assert_eq!(cut.cut, Some(at(11, 12, 5, 0)));
    assert_eq!(bounds.until_day(previous.until), Some(date(11, 12)));
    assert!(
        bounds
            .previous_history_refusal(&previous, day(11, 13), now, None)
            .is_none()
    );
}

/// Golden 40 report 0: a day before the floor is closed once the
/// watermark reached the floor's start, and «today» is the floor day.
#[test]
fn day_before_the_floor_is_past_and_closes_at_the_floor() {
    let days = utc_to_new_york_floored();
    let bounds = days.bounds();
    let now = at(11, 12, 1, 0);
    let fresh = bounds.freshness(at(11, 12, 0, 0), day(11, 11), now);
    assert!(!fresh.current_interval_incomplete, "today is 12.11");
    assert!(fresh.is_complete);
    let lagging = bounds.freshness(at(11, 11, 23, 59), day(11, 11), now);
    assert!(!lagging.is_complete);
    assert!(bounds.is_estimated(date(11, 11)));
    assert!(!bounds.is_estimated(date(11, 12)));
    // The floor day itself is exact: 29 h.
    let floor_day = bounds
        .actual_interval(day(11, 12), None, at(11, 20, 0, 0))
        .expect("interval");
    assert_eq!(
        (floor_day.start, floor_day.end),
        (at(11, 12, 0, 0), at(11, 13, 5, 0))
    );
}

/// Golden 41 report 0: Kiritimati → Pago_Pago → UTC; the floor 12.11
/// keeps 11.11 11:03Z on 12.11, so a report of 11.11 is not «today».
#[test]
fn floor_keeps_today_after_the_last_switch() {
    let history = TimezoneHistory::from_control_plane(
        zone("UTC"),
        Some(date(11, 12)),
        Some(at(11, 11, 10, 0)),
        None,
    );
    let days = ReportDays::new(
        &request("UTC", true, at(11, 11, 11, 3)),
        history,
        Some((date(11, 12), at(11, 11, 10, 0))),
    );
    let fresh = days
        .bounds()
        .freshness(at(11, 11, 11, 3), day(11, 11), at(11, 11, 11, 3));
    assert!(!fresh.current_interval_incomplete);
    assert!(fresh.is_complete);
}

/// A paired «today» before the floor has no exact start: the comparison
/// is refused, not cut at a guess.
#[test]
fn paired_today_before_the_floor_is_refused() {
    let days = utc_to_new_york_floored();
    let bounds = days.bounds();
    let previous = PreviousPeriod {
        period: day(11, 11),
        until: Some(at(11, 11, 3, 0)),
        incomplete_baseline: false,
    };
    let refusal = bounds
        .previous_history_refusal(&previous, day(11, 12), at(11, 12, 3, 0), None)
        .expect("refused");
    assert_eq!(refusal["code"], "history_not_retained");
    assert_eq!(refusal["block"], "comparison");
    let whole = PreviousPeriod {
        until: None,
        ..previous
    };
    assert!(
        bounds
            .previous_history_refusal(&whole, day(11, 12), at(11, 13, 3, 0), None)
            .is_none(),
        "a whole past day before the floor is read by its date"
    );
    let gone =
        bounds.previous_history_refusal(&whole, day(11, 12), at(11, 13, 3, 0), Some(date(11, 12)));
    assert_eq!(
        gone.expect("aggregates gone")["code"],
        "history_not_retained"
    );
}

/// Golden 24: Kyiv springs forward on 29.03; 3.5 h of today pair with the
/// first 3.5 h of 28.03.
#[test]
fn dst_day_pairs_by_elapsed_time() {
    let kyiv = TimezoneHistory::from_switches(zone("Europe/Kyiv"), []);
    let days = ReportDays::new(&request("Europe/Kyiv", true, at(3, 29, 1, 30)), kyiv, None);
    let bounds = days.bounds();
    let now = at(3, 29, 1, 30);
    let today = bounds
        .actual_interval(day(3, 29), None, now)
        .expect("interval");
    assert_eq!(today.start, at(3, 28, 22, 0));
    let previous = bounds
        .previous_period(day(3, 29), now, None)
        .expect("previous");
    assert_eq!(previous.until, Some(at(3, 28, 1, 30)));
    let day_end = bounds.day_end(date(3, 29)).expect("end");
    assert_eq!(day_end - today.start, chrono::Duration::hours(23));
}

#[test]
fn foreign_days_are_local_days_of_the_report_zone() {
    let days = ReportDays::new(
        &request("Etc/UTC", false, at(11, 11, 12, 0)),
        TimezoneHistory::from_switches(zone("Europe/Kyiv"), []),
        None,
    );
    assert!(days.is_foreign());
    let bounds = days.bounds();
    assert!(matches!(bounds, DayBounds::Local(_)));
    let until = Some(at(11, 10, 23, 30));
    for d in [10, 11] {
        assert_eq!(
            bounds.day_cut(date(11, d), until, at(11, 11, 12, 0)),
            matching_day_cut(date(11, d), until, zone("Etc/UTC"), at(11, 11, 12, 0)),
        );
    }
    // The project's analytic days stay Kyiv's.
    assert_eq!(
        days.project_days().day_start(date(11, 11)),
        Some(at(11, 10, 22, 0))
    );
}

/// A project after a materialized switch: `zone` from `floor_start` on,
/// the floor `floor_date`.
fn floored(
    zone_name: &'static str,
    floor_date: NaiveDate,
    floor_start: DateTime<Utc>,
) -> ReportDays {
    let history = TimezoneHistory::from_control_plane(
        zone(zone_name),
        Some(floor_date),
        Some(floor_start),
        None,
    );
    ReportDays::new(
        &request(zone_name, true, at(11, 20, 12, 0)),
        history,
        Some((floor_date, floor_start)),
    )
}

fn span(days: &ReportDays, d: u32) -> (DateTime<Utc>, DateTime<Utc>) {
    let interval = days
        .bounds()
        .actual_interval(day(11, d), None, at(11, 20, 12, 0))
        .expect("interval");
    (interval.start, interval.end)
}

/// Kyiv → New York at Kyiv midnight 12.11 (11.11 22Z): the days before the
/// floor keep Kyiv's offset, the switch day is 31 h.
#[test]
fn pre_floor_days_keep_the_old_offset_after_a_jump_west() {
    let days = floored("America/New_York", date(11, 12), at(11, 11, 22, 0));
    assert_eq!(span(&days, 10), (at(11, 9, 22, 0), at(11, 10, 22, 0)));
    assert_eq!(span(&days, 11), (at(11, 10, 22, 0), at(11, 11, 22, 0)));
    assert_eq!(span(&days, 12), (at(11, 11, 22, 0), at(11, 13, 5, 0)));
}

/// New York → Kyiv at New York midnight 12.11 (12.11 05Z): the days before
/// the floor keep New York's offset, the switch day is 17 h.
#[test]
fn pre_floor_days_keep_the_old_offset_after_a_jump_east() {
    let days = floored("Europe/Kyiv", date(11, 12), at(11, 12, 5, 0));
    assert_eq!(span(&days, 11), (at(11, 11, 5, 0), at(11, 12, 5, 0)));
    assert_eq!(span(&days, 12), (at(11, 12, 5, 0), at(11, 12, 22, 0)));
}

/// Golden 41: Kiritimati → Pago_Pago at 11.11 10Z raised the floor to
/// 12.11; Pago_Pago → UTC at 12.11 11Z (S) did not raise it, so the floor
/// keeps its start 11.11 10Z ≠ S, and the estimate is anchored there.
#[test]
fn estimate_is_anchored_at_the_floor_start_not_the_last_switch() {
    let days = floored("UTC", date(11, 12), at(11, 11, 10, 0));
    assert_eq!(span(&days, 11), (at(11, 10, 10, 0), at(11, 11, 10, 0)));
    assert_eq!(span(&days, 12), (at(11, 11, 10, 0), at(11, 13, 0, 0)));
    let switch = at(11, 12, 11, 0);
    assert!(span(&days, 11).1 < switch);
}

/// Review S10b: a report zone east of the project's. Kyiv's 10.11 starts
/// at 9.11 22Z, inside New York's analytic 9.11, whose raw is gone when
/// `raw_floor_date` is 10.11: a raw-path report from 10.11 is refused, and
/// its `allowed_period` starts at 11.11, as the estimate's.
#[test]
fn foreign_report_day_touching_a_gone_analytic_day_is_refused() {
    let new_york = TimezoneHistory::from_switches(zone("America/New_York"), []);
    let days = ReportDays::new(
        &request("Europe/Kyiv", false, at(11, 20, 12, 0)),
        new_york,
        None,
    );
    let raw_floor = days.report_raw_floor(Some(date(11, 10)));
    assert_eq!(raw_floor, Some(date(11, 11)));
    let route = crate::report_route::funnel_route();
    let period = Period {
        from: date(11, 10),
        to: date(11, 15),
    };
    route
        .check_floors(period, None, raw_floor)
        .expect("decided with the markers");
    let reject = route
        .check_raw_limits(period, raw_floor, &std::collections::BTreeMap::new())
        .unwrap_err();
    assert_eq!(reject.code(), "raw_not_retained");
    let details = reject.details().expect("details");
    assert_eq!(details["allowed_period"]["from"], "2026-11-11");
    assert_eq!(details["allowed_period"]["to"], "2026-11-15");
    // West of the project, the report day starts inside the floor's own
    // analytic day: nothing gone is touched.
    let kyiv = TimezoneHistory::from_switches(zone("Europe/Kyiv"), []);
    let west = ReportDays::new(
        &request("America/New_York", false, at(11, 20, 12, 0)),
        kyiv,
        None,
    );
    assert_eq!(
        west.report_raw_floor(Some(date(11, 10))),
        Some(date(11, 10))
    );
    // The project timezone keeps the floor itself.
    assert_eq!(
        utc_to_new_york_floored().report_raw_floor(Some(date(11, 10))),
        Some(date(11, 10))
    );
}
