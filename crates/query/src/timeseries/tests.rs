use super::*;
use crate::collect::Agg15mBucket;
use crate::gaps::{GapReason, Interval};
use crate::period::Period;
use crate::routing::{DayPlan, DaySource, PeriodPlan};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use metrilark_ingestion::time::TimezoneHistory;
use metrilark_metrics::DayTotals;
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

fn utc_history() -> TimezoneHistory {
    TimezoneHistory::from_switches(zone("Etc/UTC"), [])
}

/// The previous side as the old single-call API took it.
struct PreviousReadings<'a> {
    readings: &'a SideReadings,
    period_days: i64,
    until: Option<DateTime<Utc>>,
}

/// Windows then values, as `SeriesSetup` chains them.
fn point_values(
    grid: &[GridPoint],
    bounds: DayBounds<'_>,
    now: DateTime<Utc>,
    gaps: &[(DateTime<Utc>, DateTime<Utc>, GapReason)],
    current: &SideReadings,
    previous: Option<PreviousReadings<'_>>,
) -> Option<Vec<PointValues>> {
    let shift = previous.as_ref().map(|p| PairedShift {
        period_days: p.period_days,
        until: p.until,
    });
    let windows = point_windows(grid, bounds, now, shift)?;
    Some(super::point_values(
        &windows,
        gaps,
        current,
        previous.map(|p| p.readings),
    ))
}

fn period(from: NaiveDate, to: NaiveDate) -> Period {
    Period { from, to }
}

#[test]
fn week_starts_on_monday_and_month_on_the_first_clipped_by_the_period() {
    let history = utc_history();
    let span = period(date(2026, 1, 28), date(2026, 3, 3));
    let now = at(2026, 12, 2, 0);
    let weeks = series_grid(
        span,
        SeriesInterval::Week,
        DayBounds::project(&history),
        now,
    )
    .expect("grid");
    let starts: Vec<_> = weeks.iter().map(|p| p.first_day.to_string()).collect();
    assert_eq!(
        starts,
        [
            "2026-01-28",
            "2026-02-02",
            "2026-02-09",
            "2026-02-16",
            "2026-02-23",
            "2026-03-02"
        ]
    );
    assert_eq!(weeks.last().expect("last").end, at(2026, 3, 4, 0));
    assert!(weeks.iter().all(|p| !p.incomplete));

    let months = series_grid(
        span,
        SeriesInterval::Month,
        DayBounds::project(&history),
        now,
    )
    .expect("grid");
    let bounds: Vec<_> = months.iter().map(|p| (p.start, p.end)).collect();
    assert_eq!(
        bounds,
        [
            (at(2026, 1, 28, 0), at(2026, 2, 1, 0)),
            (at(2026, 2, 1, 0), at(2026, 3, 1, 0)),
            (at(2026, 3, 1, 0), at(2026, 3, 4, 0)),
        ]
    );
}

#[test]
fn series_ends_with_the_point_that_contains_now_even_at_its_first_instant() {
    let history = utc_history();
    let span = period(date(2026, 3, 1), date(2026, 3, 5));
    let now = at(2026, 3, 3, 0);
    let days =
        series_grid(span, SeriesInterval::Day, DayBounds::project(&history), now).expect("grid");
    assert_eq!(days.len(), 3, "no points after the one with now");
    let last = days.last().expect("last");
    assert_eq!(last.start, now);
    assert!(last.incomplete);
    assert!(days[..2].iter().all(|p| !p.incomplete));
}

#[test]
fn days_follow_dst_and_the_29_hour_day_of_a_timezone_switch() {
    let kyiv = zone("Europe/Kyiv");
    let history = TimezoneHistory::from_switches(kyiv, []);
    let span = period(date(2026, 3, 29), date(2026, 3, 29));
    let days = series_grid(
        span,
        SeriesInterval::Day,
        DayBounds::project(&history),
        at(2026, 12, 1, 0),
    )
    .expect("grid");
    assert_eq!(days[0].end - days[0].start, chrono::Duration::hours(23));

    // UTC → America/New_York at 12.11 00Z (ADR example): 12.11 lasts 29 h.
    let switched = TimezoneHistory::from_switches(
        zone("America/New_York"),
        [(zone("Etc/UTC"), at(2026, 11, 12, 0))],
    );
    let span = period(date(2026, 11, 12), date(2026, 11, 13));
    let days = series_grid(
        span,
        SeriesInterval::Day,
        DayBounds::project(&switched),
        at(2026, 12, 1, 0),
    )
    .expect("grid");
    assert_eq!(
        (days[0].start, days[0].end),
        (at(2026, 11, 12, 0), at(2026, 11, 13, 5))
    );
    assert_eq!(days[1].end, at(2026, 11, 14, 5));
}

#[test]
fn paired_point_shifts_dates_and_takes_their_own_boundaries() {
    let history = TimezoneHistory::from_switches(zone("Europe/Kyiv"), []);
    let span = period(date(2026, 3, 30), date(2026, 3, 30));
    let days = series_grid(
        span,
        SeriesInterval::Day,
        DayBounds::project(&history),
        at(2026, 12, 1, 0),
    )
    .expect("grid");
    let paired = days[0]
        .paired(1, DayBounds::project(&history))
        .expect("paired");
    assert_eq!(paired.first_day, date(2026, 3, 29));
    assert_eq!(paired.end - paired.start, chrono::Duration::hours(23));
}

fn day_totals(pageviews: u64, visits: u64, bounces: u64) -> DayTotals {
    DayTotals {
        visitors: visits,
        visits,
        pageviews,
        events: 0,
        server_events: 0,
        visit_pageviews: pageviews,
        bounces,
        duration_us: 0,
    }
}

#[test]
fn points_sum_days_and_a_covered_point_is_unavailable() {
    let history = utc_history();
    let span = period(date(2026, 3, 1), date(2026, 3, 3));
    let now = at(2026, 3, 3, 12);
    let grid =
        series_grid(span, SeriesInterval::Day, DayBounds::project(&history), now).expect("grid");
    let readings = SideReadings::Days(BTreeMap::from([
        (date(2026, 3, 1), day_totals(2, 1, 0)),
        (date(2026, 3, 3), day_totals(1, 1, 1)),
    ]));
    // 02.03 entirely in a gap; 03.03 only partly (until now) — it counts.
    let gaps = [(
        at(2026, 3, 2, 0),
        at(2026, 3, 3, 6),
        GapReason::JournalNewEpoch,
    )];
    let values = point_values(
        &grid,
        DayBounds::project(&history),
        now,
        &gaps,
        &readings,
        None,
    )
    .expect("values");
    let series = assemble_timeseries(
        "bounce_rate",
        SeriesInterval::Day,
        &values,
        SeriesComparison::None,
        true,
    );
    let points = series["points"].as_array().expect("points");
    assert_eq!(points[0]["value"], 0.0);
    assert_eq!(points[0]["numerator"], 0);
    assert_eq!(points[0]["denominator"], 1);
    assert_eq!(points[0]["low_sample"], true);
    assert_eq!(points[1]["value"], serde_json::Value::Null);
    assert_eq!(points[1]["reason"], "data_unavailable");
    assert!(points[1].get("numerator").is_none());
    assert_eq!(points[2]["value"], 1.0);
    assert_eq!(points[2]["incomplete"], true);
    assert_eq!(series["unit"], "fraction");
    assert_eq!(series["estimate"], true);
    assert!(series.get("basis").is_none());
}

#[test]
fn incomplete_baseline_marks_every_point_without_previous_numbers() {
    let history = utc_history();
    let span = period(date(2026, 11, 10), date(2026, 11, 11));
    let now = at(2026, 11, 11, 12);
    let grid =
        series_grid(span, SeriesInterval::Day, DayBounds::project(&history), now).expect("grid");
    let readings = SideReadings::Days(BTreeMap::from([(date(2026, 11, 10), day_totals(2, 2, 2))]));
    let values = point_values(
        &grid,
        DayBounds::project(&history),
        now,
        &[],
        &readings,
        None,
    )
    .expect("values");
    let series = assemble_timeseries(
        "bounce_rate",
        SeriesInterval::Day,
        &values,
        SeriesComparison::IncompleteBaseline,
        true,
    );
    for point in series["points"].as_array().expect("points") {
        assert_eq!(point["previous"], serde_json::Value::Null);
        assert_eq!(point["previous_reason"], "incomplete_baseline");
        assert!(point.get("previous_numerator").is_none());
        assert!(point.get("previous_denominator").is_none());
        assert!(point.get("change").is_none());
    }
}

fn compared_bounce(gaps: &[(DateTime<Utc>, DateTime<Utc>, GapReason)]) -> serde_json::Value {
    let history = utc_history();
    let span = period(date(2026, 3, 3), date(2026, 3, 3));
    let now = at(2026, 3, 3, 12);
    let until = at(2026, 3, 2, 12);
    let grid =
        series_grid(span, SeriesInterval::Day, DayBounds::project(&history), now).expect("grid");
    let current = SideReadings::Days(BTreeMap::from([(date(2026, 3, 3), day_totals(1, 1, 1))]));
    let previous = SideReadings::Days(BTreeMap::new());
    let values = point_values(
        &grid,
        DayBounds::project(&history),
        now,
        gaps,
        &current,
        Some(PreviousReadings {
            readings: &previous,
            period_days: 1,
            until: Some(until),
        }),
    )
    .expect("values");
    let series = assemble_timeseries(
        "bounce_rate",
        SeriesInterval::Day,
        &values,
        SeriesComparison::Previous,
        true,
    );
    series["points"][0].clone()
}

#[test]
fn paired_point_ends_at_until_for_its_values_and_gaps() {
    // Nothing before `until`: 0/0, and low_sample from the paired 0.
    let point = compared_bounce(&[]);
    assert_eq!(point["previous"], serde_json::Value::Null);
    assert_eq!(point["previous_reason"], "no_denominator");
    assert_eq!(point["previous_numerator"], 0);
    assert_eq!(point["previous_denominator"], 0);
    assert_eq!(point["low_sample"], true);
    // A gap over the paired day up to `until` covers its actual interval.
    let point = compared_bounce(&[(
        at(2026, 3, 2, 0),
        at(2026, 3, 2, 12),
        GapReason::JournalNewEpoch,
    )]);
    assert_eq!(point["previous_reason"], "data_unavailable");
    assert!(point.get("previous_denominator").is_none());
}

#[test]
fn foreign_points_take_buckets_by_local_day_and_null_visitors() {
    let kyiv = zone("Europe/Kyiv");
    let span = period(date(2026, 11, 10), date(2026, 11, 10));
    let now = at(2026, 11, 11, 10);
    let grid = series_grid(span, SeriesInterval::Day, DayBounds::Local(kyiv), now).expect("grid");
    let bucket = |hour: u32, pageviews: u64| Agg15mBucket {
        analytic_date: date(2026, 11, 10),
        bucket_utc: at(2026, 11, 9, 0) + chrono::Duration::hours(i64::from(hour)),
        totals: DayTotals {
            pageviews,
            ..DayTotals::default()
        },
    };
    // 22:00Z on 09.11 is Kyiv 00:00 of 10.11; 22:00Z on 10.11 is 11.11.
    let readings = SideReadings::Buckets(vec![bucket(21, 1), bucket(22, 2), bucket(46, 4)]);
    let values =
        point_values(&grid, DayBounds::Local(kyiv), now, &[], &readings, None).expect("values");
    let pageviews = assemble_timeseries(
        "pageviews",
        SeriesInterval::Day,
        &values,
        SeriesComparison::None,
        false,
    );
    assert_eq!(pageviews["points"][0]["value"], 2);
    let visitors = assemble_timeseries(
        "visitors",
        SeriesInterval::Day,
        &values,
        SeriesComparison::None,
        false,
    );
    assert_eq!(visitors["unit"], "visitor_days");
    assert_eq!(visitors["basis"], "daily_unique_sum");
    assert_eq!(
        visitors["points"][0]["reason"],
        "timezone_differs_from_project"
    );
}

#[test]
fn side_reads_cut_the_day_with_the_side_end_and_skip_later_days() {
    let history = utc_history();
    let plan = PeriodPlan {
        days: vec![
            DayPlan {
                date: date(2026, 11, 9),
                source: DaySource::Aggregates { metrics_v: 1 },
            },
            DayPlan {
                date: date(2026, 11, 10),
                source: DaySource::Aggregates { metrics_v: 1 },
            },
            DayPlan {
                date: date(2026, 11, 11),
                source: DaySource::Raw,
            },
        ],
        legacy_metrics_v_days: vec![],
    };
    let span = Interval {
        start: at(2026, 11, 9, 0),
        end: at(2026, 11, 10, 12),
    };
    let reads =
        side_reads(&plan, ProjectDays::new(&history, None), span, false, false).expect("reads");
    assert_eq!(
        reads,
        [
            (date(2026, 11, 9), DayRead::Aggregates),
            (
                date(2026, 11, 10),
                DayRead::Raw {
                    cut: Some(at(2026, 11, 10, 12))
                }
            ),
        ]
    );
    assert!(reads_raw_before(&reads, Some(date(2026, 11, 11))));
    assert!(!reads_raw_before(&reads, Some(date(2026, 11, 10))));

    let forced =
        side_reads(&plan, ProjectDays::new(&history, None), span, true, false).expect("reads");
    assert_eq!(forced[0], (date(2026, 11, 9), DayRead::Raw { cut: None }));
}

#[test]
fn metric_and_interval_parsing_use_closed_codes() {
    assert_eq!(parse_metric(Some("visit_duration")), Ok("visit_duration"));
    assert_eq!(
        parse_metric(None).map_err(|e| e.details()),
        Err(Some(
            serde_json::json!({"fields":[{"path":"query.metric","code":"required"}]})
        ))
    );
    assert!(parse_metric(Some("sessions")).is_err());
    assert_eq!(SeriesInterval::parse(None), Ok(SeriesInterval::Day));
    assert!(SeriesInterval::parse(Some("year")).is_err());
    assert!(is_goal_metric("goal_events") && !is_goal_metric("events"));
}

#[test]
fn visit_duration_points_keep_microseconds() {
    let history = utc_history();
    let span = period(date(2026, 11, 20), date(2026, 11, 20));
    let now = at(2026, 12, 2, 0);
    let grid =
        series_grid(span, SeriesInterval::Day, DayBounds::project(&history), now).expect("grid");
    let readings = SideReadings::Days(BTreeMap::from([(
        date(2026, 11, 20),
        DayTotals {
            visits: 1,
            duration_us: 1,
            ..DayTotals::default()
        },
    )]));
    let values = point_values(
        &grid,
        DayBounds::project(&history),
        now,
        &[],
        &readings,
        None,
    )
    .expect("values");
    let series = assemble_timeseries(
        "visit_duration",
        SeriesInterval::Day,
        &values,
        SeriesComparison::None,
        true,
    );
    let point = &series["points"][0];
    assert_eq!(point["numerator"], 0.000001);
    assert_eq!(point["denominator"], 1);
    assert_eq!(point["value"], 0.0);
}
