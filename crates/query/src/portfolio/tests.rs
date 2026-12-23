//! E7 (3-10 S7): Q6 period checks, per-project «today», totals and the
//! collection status branches.

use super::*;
use crate::goal_rows::GoalSpec;
use crate::goals::{GoalSide, goal_dim_key};
use crate::overview::SideTotals;
use chrono::{Duration, TimeZone};
use metrilark_ingestion::time::TimezoneHistory;
use metrilark_metrics::DayTotals;
use serde_json::{Value, json};

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("instant")
        .with_timezone(&Utc)
}

fn date(text: &str) -> NaiveDate {
    text.parse().expect("date")
}

fn frame(zone: &str) -> ProjectFrame {
    ProjectFrame {
        zone: zone.parse().expect("zone"),
        first_analytic_date: Some(date("2026-01-01")),
        agg_floor: None,
        raw_floor: None,
    }
}

/// `plan_project` for a project without timezone switches.
fn plan_of(
    req: &PortfolioRequest,
    frame: &ProjectFrame,
    facts: &BTreeMap<NaiveDate, DayFacts>,
    merged: &[MergedGap],
) -> ProjectPlan {
    let history = TimezoneHistory::from_switches(frame.zone, []);
    plan_project(req, frame, ProjectDays::new(&history, None), facts, merged)
}

fn request(from: &str, to: &str, compare: CompareMode, now: &str) -> PortfolioRequest {
    PortfolioRequest {
        period: Period {
            from: date(from),
            to: date(to),
        },
        compare,
        now: at(now),
    }
}

fn side(visitors: u64, pageviews: u64, converted: u64, unavailable: bool) -> SideNumbers {
    SideNumbers {
        totals: SideTotals {
            totals: DayTotals {
                visitors,
                pageviews,
                ..DayTotals::default()
            },
            unavailable,
        },
        goal: GoalSide {
            converted_visitor_days: converted,
            goal_events: converted,
            unavailable,
        },
    }
}

fn goal(source_class: Option<&str>) -> GoalSpec {
    let mut matcher = json!({"type": "event", "name": "signup"});
    if let Some(class) = source_class {
        matcher["source_class"] = json!(class);
    }
    GoalSpec {
        goal_id: "goal_x".into(),
        name: "Signup".into(),
        key: goal_dim_key(&matcher).expect("goal"),
    }
}

fn project(
    current: SideNumbers,
    previous: Option<SideNumbers>,
    incomplete_baseline: bool,
    goal: Option<GoalSpec>,
) -> ProjectNumbers {
    ProjectNumbers {
        compare: CompareMode::PreviousPeriod,
        current,
        previous,
        incomplete_baseline,
        goal,
    }
}

fn metric<'a>(metrics: &'a [Value], key: &str) -> &'a Value {
    metrics
        .iter()
        .find(|m| m["key"] == key)
        .unwrap_or_else(|| panic!("{key}"))
}

/// Q6: `period_in_future` only past the easternmost «today»; no project — UTC.
#[test]
fn the_period_is_in_the_future_only_after_every_projects_today() {
    let now = at("2026-11-12T12:00:00Z");
    let east: Tz = "Pacific/Kiritimati".parse().expect("zone");
    let west: Tz = "Pacific/Pago_Pago".parse().expect("zone");
    let today_east = "2026-11-13";
    let ok = validate_portfolio_query(today_east, today_east, None, &[west, east], now);
    assert!(ok.is_ok(), "the eastern project is in 13.11 already");
    let refused = validate_portfolio_query(today_east, today_east, None, &[west], now)
        .expect_err("Pago_Pago is still in 11.11");
    let in_future = |reject: &ReportReject| {
        reject.details().expect("fields")["fields"][0]["code"] == "period_in_future"
    };
    assert!(in_future(&refused), "{refused:?}");
    let utc = validate_portfolio_query(today_east, today_east, None, &[], now)
        .expect_err("no project: UTC");
    assert!(in_future(&utc), "{utc:?}");
}

/// The latest non-NULL `agg_floor_date` of the projects decides.
#[test]
fn history_is_checked_against_the_latest_agg_floor() {
    let period = Period {
        from: date("2026-11-01"),
        to: date("2026-11-10"),
    };
    assert!(check_portfolio_history(period, [None, Some(date("2026-10-01"))]).is_ok());
    let refused = check_portfolio_history(
        period,
        [Some(date("2026-10-01")), Some(date("2026-11-05")), None],
    )
    .expect_err("11-05 is later than from");
    assert_eq!(refused.code(), "history_not_retained");
    assert_eq!(
        refused.details().expect("allowed_period")["allowed_period"]["from"],
        "2026-11-05"
    );
}

/// Each project in its own zone: one has «today» in the period (raw, cut
/// at now), the other's «today» is before `from` — nothing to read.
#[test]
fn different_zones_have_different_todays() {
    let req = request(
        "2026-11-13",
        "2026-11-13",
        CompareMode::None,
        "2026-11-12T12:00:00Z",
    );
    let facts = BTreeMap::new();
    let east = plan_of(&req, &frame("Pacific/Kiritimati"), &facts, &[]);
    assert_eq!(
        east.current.days,
        vec![DayRead {
            date: date("2026-11-13"),
            source: DaySource::Raw,
            cut: Some(req.now),
        }]
    );
    let west = plan_of(&req, &frame("Pacific/Pago_Pago"), &facts, &[]);
    assert!(west.current.days.is_empty());
    assert!(
        !west.current.unavailable,
        "an empty interval is zeros, not a gap"
    );
}

/// A paired «today» reads raw before `until` and makes the class `raw`.
#[test]
fn the_paired_today_reads_raw_up_to_until_and_flips_the_class() {
    let req = request(
        "2026-11-12",
        "2026-11-12",
        CompareMode::PreviousPeriod,
        "2026-11-12T22:30:31Z",
    );
    let utc = frame("Etc/UTC");
    let plan = plan_of(&req, &utc, &BTreeMap::new(), &[]);
    let until = at("2026-11-11T22:30:31Z");
    assert_eq!(plan.comparison_until(), Some(until));
    let Baseline::Read(side) = &plan.baseline else {
        panic!("full baseline");
    };
    assert_eq!(side.days[0].cut, Some(until));
    assert_eq!(side.days[0].source, DaySource::Raw);
    assert_eq!(portfolio_class(&req, &[utc]), ReportClass::Raw);
    let none = request(
        "2026-11-12",
        "2026-11-12",
        CompareMode::None,
        "2026-11-12T22:30:31Z",
    );
    assert_eq!(portfolio_class(&none, &[utc]), ReportClass::AggregatesShort);
}

/// S7-3: a baseline older than the project's aggregates is unavailable.
#[test]
fn a_baseline_before_the_agg_floor_is_not_retained() {
    let req = request(
        "2026-11-10",
        "2026-11-10",
        CompareMode::PreviousPeriod,
        "2026-11-12T00:00:00Z",
    );
    let floored = ProjectFrame {
        agg_floor: Some(date("2026-11-10")),
        ..frame("Etc/UTC")
    };
    let plan = plan_of(&req, &floored, &BTreeMap::new(), &[]);
    assert_eq!(plan.baseline, Baseline::NotRetained);
    let numbers = project_numbers(&plan, req.compare, &BTreeMap::new(), None);
    let visitors = &numbers.metrics()[0];
    assert_eq!(visitors["previous_reason"], "data_unavailable");
}

/// One project with `incomplete_baseline` nulls `previous` and `change`
/// of every total.
#[test]
fn one_incomplete_baseline_nulls_the_totals_comparison() {
    let projects = [
        project(
            side(2, 2, 1, false),
            Some(side(1, 1, 1, false)),
            false,
            Some(goal(None)),
        ),
        project(side(1, 1, 1, false), None, true, Some(goal(None))),
    ];
    let totals = numbers::totals(&projects, CompareMode::PreviousPeriod);
    for total in &totals {
        assert_eq!(total["previous"], Value::Null, "{total}");
        assert_eq!(total["change_reason"], "incomplete_baseline", "{total}");
    }
    assert_eq!(metric(&totals, "visitors")["value"], 3);
    assert_eq!(
        metric(&totals, "visitors")["basis"],
        "project_daily_unique_sum"
    );
    assert_eq!(metric(&totals, "conversion_rate")["numerator"], 2);
    assert_eq!(metric(&totals, "conversion_rate")["denominator"], 3);
}

/// Null everywhere → null `data_unavailable`; one null project is left
/// out of the sums.
#[test]
fn totals_skip_null_projects_and_are_null_when_all_are() {
    let gap = side(0, 0, 0, true);
    let all = [
        project(gap, None, false, Some(goal(None))),
        project(gap, None, false, None),
    ];
    let totals = numbers::totals(&all, CompareMode::None);
    for total in &totals {
        assert_eq!(total["reason"], "data_unavailable", "{total}");
    }
    let some = [
        project(gap, None, false, Some(goal(None))),
        project(side(1, 2, 0, false), None, false, None),
    ];
    let totals = numbers::totals(&some, CompareMode::None);
    assert_eq!(metric(&totals, "pageviews")["value"], 2);
    assert_eq!(
        metric(&totals, "conversion_rate")["reason"],
        "data_unavailable"
    );
}

/// metrics.md «Портфель»: a project is never left out because of
/// `no_visitor_identity`. Were a server primary goal stored, the project
/// keeps its row and counters; only its conversion is not summed.
#[test]
fn no_visitor_identity_does_not_exclude_a_project() {
    let server = project(
        side(5, 7, 0, false),
        None,
        false,
        Some(goal(Some("trusted_server"))),
    );
    assert_eq!(
        metric(&server.metrics(), "conversion_rate")["reason"],
        "no_visitor_identity"
    );
    let browser = project(side(2, 2, 1, false), None, false, Some(goal(None)));
    let totals = numbers::totals(&[server, browser], CompareMode::None);
    assert_eq!(metric(&totals, "visitors")["value"], 7);
    assert_eq!(metric(&totals, "pageviews")["value"], 9);
    assert_eq!(metric(&totals, "conversion_rate")["numerator"], 1);
    assert_eq!(metric(&totals, "conversion_rate")["denominator"], 2);
}

/// Every branch of `collection.status`, in the order of OpenAPI.
#[test]
fn every_collection_status_branch() {
    let now = Utc.with_ymd_and_hms(2026, 11, 12, 12, 0, 0).unwrap();
    let fresh = Some(now - Duration::seconds(10));
    let stale = Some(now - Duration::seconds(181));
    let last = Some(now - Duration::minutes(5));
    let cases = [
        (stale, last, last, "check_unavailable"),
        (None, last, last, "check_unavailable"),
        (fresh, None, last, "never_received"),
        (fresh, last, None, "processing_delayed"),
        (
            fresh,
            last,
            Some(now - Duration::minutes(10)),
            "processing_delayed",
        ),
        (
            fresh,
            Some(now - Duration::hours(25)),
            Some(now),
            "no_recent_events",
        ),
        (fresh, last, Some(now), "receiving"),
        (fresh, Some(now - NO_RECENT_LIMIT), Some(now), "receiving"),
    ];
    let edges = [
        // Exactly 180 s since the flush is not stale yet; a moment more is.
        (Some(now - Duration::seconds(180)), last, last, "receiving"),
        (
            Some(now - Duration::seconds(180) - Duration::microseconds(1)),
            last,
            last,
            "check_unavailable",
        ),
        // Exactly 120 s behind the watermark is not delayed; past it is.
        (
            fresh,
            Some(now - Duration::seconds(60)),
            Some(now - Duration::seconds(120)),
            "receiving",
        ),
        (
            fresh,
            Some(now - Duration::seconds(60)),
            Some(now - Duration::seconds(121)),
            "processing_delayed",
        ),
        (fresh, Some(now - Duration::seconds(120)), None, "receiving"),
        (
            fresh,
            Some(now - Duration::seconds(121)),
            None,
            "processing_delayed",
        ),
    ];
    for (flushed, accepted, processed, expected) in cases.into_iter().chain(edges) {
        assert_eq!(
            collection_status(flushed, accepted, processed, now),
            expected,
            "{flushed:?} {accepted:?} {processed:?}"
        );
    }
}

/// Review M1 a (decision S7-10): a project created a week ago, asked for
/// 762 days, reads no raw day before its first analytic day, and a day
/// wholly in a gap is `Empty` too; only its own days with no marker read
/// raw.
#[test]
fn no_raw_day_before_the_first_analytic_day_or_wholly_in_a_gap() {
    let req = request(
        "2024-10-12",
        "2026-11-12",
        CompareMode::None,
        "2026-11-12T12:00:00Z",
    );
    assert_eq!(req.period.day_count(), 762);
    let new = ProjectFrame {
        first_analytic_date: Some(date("2026-11-05")),
        ..frame("Etc/UTC")
    };
    let gap = (
        at("2026-11-07T00:00:00Z"),
        at("2026-11-08T00:00:00Z"),
        GapReason::JournalNewEpoch,
    );
    let plan = plan_of(&req, &new, &BTreeMap::new(), &[gap]);
    let raw: Vec<NaiveDate> = plan
        .current
        .days
        .iter()
        .filter(|day| day.source == DaySource::Raw)
        .map(|day| day.date)
        .collect();
    let expected: Vec<NaiveDate> = [
        "2026-11-05",
        "2026-11-06",
        "2026-11-08",
        "2026-11-09",
        "2026-11-10",
        "2026-11-11",
        "2026-11-12",
    ]
    .into_iter()
    .map(date)
    .collect();
    assert_eq!(raw, expected);
    assert_eq!(plan.current.days.len(), 762, "every day is still planned");
    let emptied = plan
        .current
        .days
        .iter()
        .filter(|day| day.source == DaySource::Empty)
        .count();
    assert_eq!(emptied, 762 - expected.len());
    // Today is cut at now: a gap up to now empties it as well.
    let to_now = (
        at("2026-11-12T00:00:00Z"),
        req.now,
        GapReason::JournalNewEpoch,
    );
    let plan = plan_of(&req, &new, &BTreeMap::new(), &[to_now]);
    let today = plan.current.days.last().expect("today");
    assert_eq!(today.source, DaySource::Empty);
}

/// Review m6: without a comparison only the period is read.
#[test]
fn the_read_window_has_no_previous_period_without_a_comparison() {
    let none = request(
        "2026-11-10",
        "2026-11-12",
        CompareMode::None,
        "2026-11-12T12:00:00Z",
    );
    assert_eq!(read_window(&none), (date("2026-11-10"), date("2026-11-12")));
    let previous = PortfolioRequest {
        compare: CompareMode::PreviousPeriod,
        ..none
    };
    assert_eq!(
        read_window(&previous),
        (date("2026-11-07"), date("2026-11-12"))
    );
}

/// Review m2 (decision S7-13): one project's null comparison side makes
/// the totals' `previous` and `change` null, as `incomplete_baseline` does.
#[test]
fn one_unavailable_baseline_nulls_the_totals_comparison() {
    let projects = [
        project(
            side(2, 2, 1, false),
            Some(side(1, 1, 1, false)),
            false,
            Some(goal(None)),
        ),
        project(
            side(5, 5, 1, false),
            Some(side(0, 0, 0, true)),
            false,
            Some(goal(None)),
        ),
    ];
    let totals = numbers::totals(&projects, CompareMode::PreviousPeriod);
    for total in &totals {
        assert_eq!(total["previous"], Value::Null, "{total}");
        assert_eq!(total["change"], Value::Null, "{total}");
    }
    assert_eq!(metric(&totals, "visitors")["value"], 7);
    assert_eq!(metric(&totals, "conversion_rate")["numerator"], 2);
    let available = [projects[0].clone()];
    let totals = numbers::totals(&available, CompareMode::PreviousPeriod);
    assert_eq!(metric(&totals, "visitors")["previous"], 1);
}
