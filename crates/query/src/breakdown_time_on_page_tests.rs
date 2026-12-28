//! `time_on_page` in breakdown rows (metrics.md «Метрики», ADR-0011).

use super::*;

fn engaged(pageviews: u64, engaged_ms: u64, engaged_pageviews: u64) -> DimTotals {
    DimTotals {
        pageviews,
        engaged_ms,
        engaged_pageviews,
        ..DimTotals::default()
    }
}

fn fold(days: &[&[(&str, DimTotals)]], limit: usize) -> BreakdownFold {
    let days: Vec<DayDimRows> = days
        .iter()
        .map(|cells| {
            let mut day = DayDimRows::default();
            for (value, totals) in *cells {
                day.push((*value).to_string(), *totals);
            }
            day
        })
        .collect();
    fold_breakdown(&days, limit, None)
}

fn keys(row: &Value) -> Vec<&str> {
    row["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .map(|metric| metric["key"].as_str().expect("key"))
        .collect()
}

fn time_on_page(row: &Value) -> Value {
    row["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .find(|metric| metric["key"] == "time_on_page")
        .cloned()
        .expect("time_on_page")
}

fn current_only(dimension: &str, current: &BreakdownFold, unavailable: bool) -> Value {
    assemble_breakdown(
        dimension,
        10,
        current,
        None,
        CompareMode::None,
        false,
        true,
        unavailable,
        false,
    )
}

/// The metric of the one row `/` against its previous totals.
fn compared(current: DimTotals, previous: DimTotals, incomplete_baseline: bool) -> Value {
    let breakdown = assemble_breakdown(
        "path",
        10,
        &fold(&[&[("/", current)]], 10),
        Some(&fold(&[&[("/", previous)]], 1000)),
        CompareMode::PreviousPeriod,
        incomplete_baseline,
        true,
        false,
        false,
    );
    time_on_page(&breakdown["rows"][0])
}

#[test]
fn a_period_is_the_mean_over_its_pageviews_not_over_its_days() {
    // 10 s on one pageview, then 2 s on each of three: 16 s / 4, not 6 s.
    let current = fold(
        &[
            &[("/", engaged(1, 10_000, 1))],
            &[("/", engaged(5, 6_000, 3))],
        ],
        10,
    );
    let metric = time_on_page(&current_only("path", &current, false)["rows"][0]);
    assert_eq!(
        metric,
        json!({"key": "time_on_page", "unit": "seconds", "value": 4.0, "numerator": 16,
            "denominator": 4, "low_sample": true, "estimate": true, "suppressed": false})
    );
}

#[test]
fn milliseconds_leave_as_exact_seconds() {
    let current = fold(&[&[("/", engaged(30, 1_001, 30))]], 10);
    let metric = time_on_page(&current_only("path", &current, false)["rows"][0]);
    assert_eq!(metric["numerator"], json!(1.001));
    assert_eq!(metric["value"], json!(0.0334));
    assert_eq!(metric["low_sample"], json!(false));
}

#[test]
fn no_report_is_no_denominator_and_a_report_of_zero_is_zero() {
    let current = fold(&[&[("/a", engaged(3, 0, 0)), ("/b", engaged(2, 0, 1))]], 10);
    let breakdown = current_only("path", &current, false);
    let none = time_on_page(&breakdown["rows"][0]);
    assert_eq!(none["value"], Value::Null);
    assert_eq!(none["reason"], "no_denominator");
    assert_eq!(
        (&none["numerator"], &none["denominator"]),
        (&json!(0), &json!(0))
    );
    let zero = time_on_page(&breakdown["rows"][1]);
    assert_eq!(zero["value"], json!(0.0));
    assert!(zero.get("reason").is_none());
}

#[test]
fn only_the_path_dimension_has_the_metric() {
    let current = fold(
        &[&[("/", engaged(1, 10_000, 1)), ("/b", engaged(1, 1, 1))]],
        1,
    );
    let path = current_only("path", &current, false);
    let with_metric = [
        "visitors",
        "visits",
        "pageviews",
        "events",
        "bounce_rate",
        "time_on_page",
    ];
    assert_eq!(keys(&path["rows"][0]), with_metric);
    assert_eq!(keys(&path["other"]), with_metric);
    for dimension in ["name", "entry_path", "exit_path", "browser", "prop:path"] {
        let other = current_only(dimension, &current, false);
        assert_eq!(keys(&other["rows"][0]), with_metric[..5], "{dimension}");
        assert_eq!(keys(&other["other"]), with_metric[..5], "{dimension}");
    }
}

#[test]
fn the_folded_tail_keeps_the_exact_metric() {
    let current = fold(
        &[&[
            ("/", engaged(9, 9_000, 9)),
            ("/a", engaged(2, 4_000, 1)),
            ("/b", engaged(1, 5_000, 2)),
        ]],
        1,
    );
    let other = time_on_page(&current_only("path", &current, false)["other"]);
    assert_eq!(
        (&other["value"], &other["denominator"]),
        (&json!(3.0), &json!(3))
    );
}

#[test]
fn a_gap_is_data_unavailable_without_numbers() {
    let metric = time_on_page(
        &current_only("path", &fold(&[&[("/", engaged(1, 1, 1))]], 10), true)["rows"][0],
    );
    assert_eq!(metric["reason"], "data_unavailable");
    assert!(metric.get("numerator").is_none() && metric.get("low_sample").is_none());
}

#[test]
fn a_change_is_relative_and_over_exact_means() {
    // 10/3 s against 10/6 s: +100 % exactly, the rounded means would differ.
    let metric = compared(engaged(40, 100_000, 30), engaged(60, 100_000, 60), false);
    assert_eq!(metric["change_kind"], "relative");
    assert_eq!(metric["change"], json!(1.0));
    assert_eq!(metric["previous_numerator"], json!(100));
    assert_eq!(metric["previous_denominator"], json!(60));
    assert_eq!(metric["low_sample"], json!(false));
}

#[test]
fn a_previous_period_without_reports_or_time_is_no_baseline() {
    let current = engaged(40, 100_000, 40);
    let no_reports = compared(current, engaged(9, 0, 0), false);
    assert_eq!(no_reports["previous"], Value::Null);
    assert_eq!(no_reports["previous_reason"], "no_denominator");
    assert_eq!(no_reports["change_reason"], "no_baseline");
    assert_eq!(no_reports["low_sample"], json!(true));

    let no_time = compared(current, engaged(9, 0, 9), false);
    assert_eq!(no_time["previous"], json!(0.0));
    assert_eq!(no_time["change"], Value::Null);
    assert_eq!(no_time["change_reason"], "no_baseline");
}

#[test]
fn no_current_value_and_an_incomplete_baseline_have_their_reasons() {
    let previous = engaged(40, 100_000, 40);
    assert_eq!(
        compared(engaged(1, 0, 0), previous, false)["change_reason"],
        "no_value"
    );
    let incomplete = compared(previous, previous, true);
    assert_eq!(incomplete["change_reason"], "incomplete_baseline");
    assert!(incomplete.get("previous_numerator").is_none());
}
