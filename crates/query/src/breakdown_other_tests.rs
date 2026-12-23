//! Period `(other)` made by the previous period alone (3-07 S6).

use super::*;

fn pageviews(count: u64) -> DimTotals {
    DimTotals {
        pageviews: count,
        ..DimTotals::default()
    }
}

fn day(pairs: &[(&str, DimTotals)]) -> DayDimRows {
    let mut rows = DayDimRows::default();
    for (value, totals) in pairs {
        rows.push((*value).to_string(), *totals);
    }
    rows
}

fn metric<'a>(row: &'a Value, key: &str) -> &'a Value {
    row["metrics"]
        .as_array()
        .and_then(|metrics| metrics.iter().find(|metric| metric["key"] == key))
        .unwrap_or_else(|| panic!("no metric {key} in {row}"))
}

/// Property seed 30709 case 02 report 6: the current period fits the
/// limit, the previous one had values the rows do not show.
#[test]
fn previous_remainder_alone_makes_the_other_row() {
    let current = fold_breakdown(&[day(&[("/a", pageviews(2))])], 3, None);
    let previous = fold_breakdown(
        &[day(&[("/a", pageviews(1)), ("/gone", pageviews(7))])],
        1000,
        None,
    );
    assert!(current.other.is_none());
    let json = assemble_breakdown(
        "path",
        3,
        &current,
        Some(&previous),
        CompareMode::PreviousPeriod,
        false,
        true,
        false,
        false,
    );
    let pageviews = metric(&json["other"], "pageviews");
    assert_eq!(
        (&pageviews["value"], &pageviews["previous"]),
        (&json!(0), &json!(7))
    );
    assert_eq!(
        metric(&json["other"], "visits")["reason"],
        "not_available_for_other"
    );
    assert_eq!(json["truncated"], false);
}

/// Without a remainder, or without comparison, there is no `other`.
#[test]
fn no_remainder_no_other_row() {
    let current = fold_breakdown(&[day(&[("/a", pageviews(2))])], 3, None);
    let previous = fold_breakdown(&[day(&[("/a", pageviews(1))])], 1000, None);
    let compared = assemble_breakdown(
        "path",
        3,
        &current,
        Some(&previous),
        CompareMode::PreviousPeriod,
        false,
        true,
        false,
        false,
    );
    assert!(compared["other"].is_null());
    let alone = assemble_breakdown(
        "path",
        3,
        &current,
        None,
        CompareMode::None,
        false,
        true,
        false,
        false,
    );
    assert!(alone["other"].is_null());
}

/// A previous remainder of server events only ranks values and shows no
/// counter: it makes no `other` row of zeros (review 3-07 S5–S7 minor 8).
#[test]
fn rank_only_previous_remainder_makes_no_other_row() {
    let server = DimTotals::of_class(
        SourceClass::TrustedServer,
        DimTotals {
            events: 5,
            ..DimTotals::default()
        },
    );
    assert!(!server.has_shown_counters() && !server.is_zero());
    let current = fold_breakdown(&[day(&[("/a", pageviews(2))])], 3, None);
    let previous = fold_breakdown(
        &[day(&[("/a", pageviews(1)), ("/server", server)])],
        1000,
        None,
    );
    let json = assemble_breakdown(
        "path",
        3,
        &current,
        Some(&previous),
        CompareMode::PreviousPeriod,
        false,
        true,
        false,
        false,
    );
    assert!(json["other"].is_null(), "{json}");
}
