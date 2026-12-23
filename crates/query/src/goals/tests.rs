use super::*;
use chrono::NaiveDate;

#[test]
fn browser_conversion_one_of_two() {
    let row = assemble_goal_row(
        "goal_x",
        "Done",
        "public_browser",
        false,
        GoalSide {
            goal_events: 2,
            converted_visitor_days: 1,
            unavailable: false,
        },
        None,
        VisitorsSide {
            visitors: 2,
            unavailable: false,
        },
        None,
        CompareMode::None,
        false,
        true,
    );
    assert_eq!(row["metrics"][0]["value"], 2);
    assert_eq!(row["metrics"][1]["value"], 0.5);
    assert_eq!(row["metrics"][1]["numerator"], 1);
    assert_eq!(row["metrics"][1]["denominator"], 2);
    assert_eq!(row["metrics"][1]["low_sample"], true);
}

#[test]
fn server_conversion_null_no_visitor_identity() {
    let row = assemble_goal_row(
        "goal_s",
        "Server",
        "trusted_server",
        true,
        GoalSide {
            goal_events: 2,
            converted_visitor_days: 0,
            unavailable: false,
        },
        None,
        VisitorsSide {
            visitors: 2,
            unavailable: false,
        },
        None,
        CompareMode::None,
        false,
        true,
    );
    assert_eq!(row["metrics"][0]["value"], 2);
    assert!(row["metrics"][1]["value"].is_null());
    assert_eq!(row["metrics"][1]["reason"], "no_visitor_identity");
    assert!(row["metrics"][1].get("numerator").is_none());
}

#[test]
fn gap_priority_over_server_and_timezone() {
    let row = assemble_goal_row(
        "goal_s",
        "Server",
        "trusted_server",
        true,
        GoalSide {
            goal_events: 0,
            converted_visitor_days: 0,
            unavailable: true,
        },
        None,
        VisitorsSide {
            visitors: 0,
            unavailable: true,
        },
        None,
        CompareMode::None,
        false,
        false,
    );
    assert_eq!(row["metrics"][0]["reason"], "data_unavailable");
    assert_eq!(row["metrics"][1]["reason"], "data_unavailable");
}

#[test]
fn timezone_nulls_browser_keeps_server_reason() {
    let browser = assemble_goal_row(
        "g1",
        "B",
        "public_browser",
        false,
        GoalSide {
            goal_events: 3,
            converted_visitor_days: 1,
            unavailable: false,
        },
        None,
        VisitorsSide {
            visitors: 2,
            unavailable: false,
        },
        None,
        CompareMode::None,
        false,
        false,
    );
    assert_eq!(browser["metrics"][0]["value"], 3);
    assert_eq!(
        browser["metrics"][1]["reason"],
        "timezone_differs_from_project"
    );

    let server = assemble_goal_row(
        "g2",
        "S",
        "trusted_server",
        true,
        GoalSide {
            goal_events: 1,
            converted_visitor_days: 0,
            unavailable: false,
        },
        None,
        VisitorsSide {
            visitors: 2,
            unavailable: false,
        },
        None,
        CompareMode::None,
        false,
        false,
    );
    assert_eq!(server["metrics"][1]["reason"], "no_visitor_identity");
}

#[test]
fn path_case_sensitive_fold() {
    let day = NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
    let cells = [GoalDimCell {
        analytic_date: day,
        source_class: "public_browser".into(),
        value: "/Done".into(),
        events: 0,
        pageviews: 2,
        visitor_days: 1,
        pageview_visitor_days: 1,
    }];
    let key = GoalDimKey {
        dimension: "path",
        value: "/Done".into(),
        source_class: "public_browser",
        pageview: true,
        trusted_server: false,
    };
    let side = fold_goal_side(&cells, &key, &[day], false);
    assert_eq!(side.goal_events, 2);
    assert_eq!(side.converted_visitor_days, 1);

    let wrong = GoalDimKey {
        value: "/done".into(),
        ..key.clone()
    };
    let miss = fold_goal_side(&cells, &wrong, &[day], false);
    assert_eq!(miss.goal_events, 0);
}

#[test]
fn comparison_previous_zero_events_no_baseline() {
    let row = assemble_goal_row(
        "g",
        "Done",
        "public_browser",
        false,
        GoalSide {
            goal_events: 2,
            converted_visitor_days: 1,
            unavailable: false,
        },
        Some(GoalSide {
            goal_events: 0,
            converted_visitor_days: 0,
            unavailable: false,
        }),
        VisitorsSide {
            visitors: 2,
            unavailable: false,
        },
        Some(VisitorsSide {
            visitors: 0,
            unavailable: false,
        }),
        CompareMode::PreviousPeriod,
        false,
        true,
    );
    assert_eq!(row["metrics"][0]["previous"], 0);
    assert_eq!(row["metrics"][0]["change_reason"], "no_baseline");
    assert_eq!(row["metrics"][1]["previous_reason"], "no_denominator");
    assert_eq!(row["metrics"][1]["previous_numerator"], 0);
    assert_eq!(row["metrics"][1]["previous_denominator"], 0);
    assert_eq!(row["metrics"][1]["change_reason"], "no_baseline");
}

#[test]
fn server_compare_change_reason_no_value() {
    let row = assemble_goal_row(
        "g",
        "S",
        "trusted_server",
        true,
        GoalSide {
            goal_events: 1,
            converted_visitor_days: 0,
            unavailable: false,
        },
        Some(GoalSide {
            goal_events: 0,
            converted_visitor_days: 0,
            unavailable: false,
        }),
        VisitorsSide::default(),
        Some(VisitorsSide::default()),
        CompareMode::PreviousPeriod,
        false,
        true,
    );
    assert_eq!(row["metrics"][1]["reason"], "no_visitor_identity");
    assert_eq!(row["metrics"][1]["previous_reason"], "no_visitor_identity");
    assert_eq!(row["metrics"][1]["change_reason"], "no_value");
}

#[test]
fn goal_dim_key_parses_match() {
    let pv = goal_dim_key(&json!({"type":"pageview","path":"/Done"})).unwrap();
    assert_eq!(pv.dimension, "path");
    assert_eq!(pv.value, "/Done");
    assert!(!pv.trusted_server);

    let srv = goal_dim_key(&json!({
        "type":"event","name":"signup","source_class":"trusted_server"
    }))
    .unwrap();
    assert_eq!(srv.source_class, "trusted_server");
    assert!(srv.trusted_server);
}

/// E3: Kyiv early-until — numerator and denominator share analytic day + cut.
#[test]
fn goals_kyiv_until_shares_analytic_day_and_cut_with_visitors() {
    use crate::routing::{DaySource, matching_day_cut, matching_day_source};
    use chrono::{TimeZone, Utc};
    use chrono_tz::Tz;

    let kyiv: Tz = "Europe/Kyiv".parse().unwrap();
    let day = NaiveDate::from_ymd_opt(2026, 11, 10).unwrap();
    // 00:30 Kyiv Nov 10 = 22:30Z Nov 9 (UTC calendar ≠ analytic day).
    let until = Utc.with_ymd_and_hms(2026, 11, 9, 22, 30, 0).unwrap();
    let now = Utc.with_ymd_and_hms(2026, 11, 10, 12, 0, 0).unwrap();
    let cut = matching_day_cut(day, Some(until), kyiv, now);
    assert!(cut.partial);
    assert_eq!(cut.cut, Some(until));

    let agg = DaySource::Aggregates { metrics_v: 1 };
    let num = matching_day_source(agg, cut.partial, false, true);
    let den = matching_day_source(agg, cut.partial, false, true);
    assert_eq!(num, DaySource::Raw);
    assert_eq!(den, num, "goals visitors use same partial→raw remapping");
    assert_eq!(
        matching_day_cut(day, Some(until), kyiv, now).cut,
        cut.cut,
        "single cut for numerator and denominator"
    );
}

/// E3: force_raw and partial today — same source; numerator ≤ denominator.
#[test]
fn goals_force_raw_and_partial_today_align_sources_and_conversion() {
    use crate::routing::{DaySource, matching_day_cut, matching_day_source};
    use chrono::{TimeZone, Utc};
    use chrono_tz::Tz;

    let kyiv: Tz = "Europe/Kyiv".parse().unwrap();
    let day = NaiveDate::from_ymd_opt(2026, 11, 10).unwrap();
    let now = Utc.with_ymd_and_hms(2026, 11, 10, 8, 0, 0).unwrap(); // 10:00 Kyiv
    let today_cut = matching_day_cut(day, None, kyiv, now);
    assert!(today_cut.partial);
    assert_eq!(today_cut.cut, Some(now));

    let agg = DaySource::Aggregates { metrics_v: 1 };
    // Partial today without filters: both remapped to raw F (not full agg_day).
    assert_eq!(
        matching_day_source(agg, today_cut.partial, false, true),
        DaySource::Raw
    );
    // force_raw (filters): every day raw for both sides.
    assert_eq!(matching_day_source(agg, false, true, true), DaySource::Raw);
    assert_eq!(
        matching_day_source(DaySource::Raw, false, true, true),
        DaySource::Raw
    );

    let converted = 3_u64;
    let visitors = 5_u64;
    assert!(converted <= visitors);
    let row = assemble_goal_row(
        "g",
        "Done",
        "public_browser",
        false,
        GoalSide {
            goal_events: 4,
            converted_visitor_days: converted,
            unavailable: false,
        },
        None,
        VisitorsSide {
            visitors,
            unavailable: false,
        },
        None,
        CompareMode::None,
        false,
        true,
    );
    assert_eq!(row["metrics"][1]["numerator"], converted);
    assert_eq!(row["metrics"][1]["denominator"], visitors);
    assert!(converted <= visitors);
}

/// 3-10 S10d: a pageview goal's numerator is the cell's pageview
/// visitor-days; an event goal's stays every visitor-day of the cell.
#[test]
fn pageview_goal_converts_pageview_visitor_days_only() {
    let day = NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
    let cells = [GoalDimCell {
        analytic_date: day,
        source_class: "public_browser".into(),
        value: "/pricing".into(),
        events: 3,
        pageviews: 1,
        visitor_days: 3,
        pageview_visitor_days: 1,
    }];
    let page = goal_dim_key(&json!({"type": "pageview", "path": "/pricing"})).expect("goal");
    let side = fold_goal_side(&cells, &page, &[day], false);
    assert_eq!((side.goal_events, side.converted_visitor_days), (1, 1));
}
