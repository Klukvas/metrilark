use super::*;

fn cell(events: u64, pageviews: u64, visits: u64, visitors: u64, bounces: u64) -> DimTotals {
    DimTotals {
        events,
        pageviews,
        visits,
        visit_pageviews: pageviews,
        bounces,
        duration_us: 0,
        visitor_days: visitors,
        ..DimTotals::default()
    }
}

fn day(pairs: &[(&str, DimTotals)]) -> DayDimRows {
    let mut d = DayDimRows::default();
    for (v, t) in pairs {
        d.push((*v).to_string(), *t);
    }
    d
}

#[test]
fn e4_order_events_desc_then_key_null_last() {
    let days = [day(&[
        ("/c", cell(0, 1, 1, 1, 0)),
        ("/a", cell(2, 2, 1, 1, 0)),
        ("/b", cell(0, 2, 1, 1, 0)),
        ("", cell(0, 1, 1, 1, 1)),
    ])];
    let fold = fold_breakdown(&days, 10, None);
    let values: Vec<&str> = fold.rows.iter().map(|(v, _)| v.as_str()).collect();
    // /a = 4, /b = 2, /c = 1, null = 1 → null after /c (same count? null has 1, /c has 1)
    // null after keys with same count → /c then ""
    assert_eq!(values, vec!["/a", "/b", "/c", ""]);
    assert!(fold.other.is_none());
    assert!(!fold.truncated);
}

#[test]
fn e4_other_not_ranked_and_visit_null_for_event_dim() {
    let days = [day(&[
        ("/a", cell(2, 2, 1, 1, 0)),
        ("/b", cell(0, 1, 1, 1, 0)),
        ("/c", cell(0, 1, 1, 1, 0)),
    ])];
    let fold = fold_breakdown(&days, 1, None);
    assert_eq!(fold.rows.len(), 1);
    assert_eq!(fold.rows[0].0, "/a");
    assert!(fold.truncated);
    let other = fold.other.expect("other");
    assert_eq!(other.pageviews, 2);
    assert_eq!(other.events, 0);
    assert!(other_nulls_visit_metrics("path"));
    assert!(!other_nulls_visit_metrics("referrer_host"));

    let json = assemble_breakdown(
        "path",
        1,
        &fold,
        None,
        CompareMode::None,
        false,
        true,
        false,
        false,
    );
    assert_eq!(json["other"]["value"], "(other)");
    let metrics = json["other"]["metrics"].as_array().unwrap();
    let visits = metrics.iter().find(|m| m["key"] == "visits").unwrap();
    assert!(visits["value"].is_null());
    assert_eq!(visits["reason"], "not_available_for_other");
    let pv = metrics.iter().find(|m| m["key"] == "pageviews").unwrap();
    assert_eq!(pv["value"], 2);
}

#[test]
fn e4_search_excludes_daily_tail_from_rows_and_other() {
    let days = [day(&[
        ("/a", cell(2, 2, 1, 1, 0)),
        ("/b", cell(0, 2, 2, 2, 1)),
        (OTHER_VALUE, cell(0, 9, 0, 0, 0)),
    ])];
    let fold = fold_breakdown(&days, 10, Some("/B"));
    assert!(fold.daily_tail_folded);
    assert_eq!(fold.rows.len(), 1);
    assert_eq!(fold.rows[0].0, "/b");
    assert_eq!(fold.rows[0].1.pageviews, 2);
    // The row stays (the day folded values), its counters without the
    // tail (metrics.md «Разбивки и дневной хвост», golden 46).
    assert!(
        fold.other.is_some_and(|other| other.is_zero()),
        "daily tail must not enter other under search"
    );
    assert!(!fold.truncated);
}

#[test]
fn e4_visit_dim_other_keeps_visit_metrics() {
    let days = [day(&[
        ("alpha.example", cell(0, 6, 1, 1, 0)),
        ("beta.example", cell(0, 1, 1, 1, 1)),
    ])];
    let fold = fold_breakdown(&days, 1, None);
    let json = assemble_breakdown(
        "referrer_host",
        1,
        &fold,
        None,
        CompareMode::None,
        false,
        true,
        false,
        false,
    );
    let visits = json["other"]["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["key"] == "visits")
        .unwrap();
    assert_eq!(visits["value"], 1);
    assert!(visits.get("reason").is_none());
}

#[test]
fn empty_string_value_serializes_as_null() {
    let fold = BreakdownFold {
        rows: vec![("".into(), cell(0, 1, 1, 1, 1))],
        other: None,
        truncated: false,
        daily_tail_folded: false,
    };
    let json = assemble_breakdown(
        "utm_source",
        10,
        &fold,
        None,
        CompareMode::None,
        false,
        true,
        false,
        false,
    );
    assert!(json["rows"][0]["value"].is_null());
}

#[test]
fn filter_risk_rank_uses_named_v_not_other_label() {
    // Values folded daily to (other) must not be searchable as "(other)".
    let days = [day(&[
        (OTHER_VALUE, cell(0, 5, 0, 0, 0)),
        ("/kept", cell(0, 1, 1, 1, 0)),
    ])];
    let fold = fold_breakdown(&days, 10, Some("(other)"));
    assert!(fold.rows.is_empty());
    assert!(fold.other.is_some_and(|other| other.is_zero()));
    assert!(fold.daily_tail_folded);
}

/// Full-day top-K drops `z`; cut-only ranking keeps it. Identity remap must
/// put cut `z` into `(other)` with cut counters (fails if cut fold is used as-is).
#[test]
fn partial_until_identity_from_full_day_not_cut_ranking() {
    let identity = day(&[
        ("a0000", cell(0, 1, 0, 0, 0)),
        (OTHER_VALUE, cell(0, 1, 0, 0, 0)), // z folded on the full day
    ]);
    let cut_naive = day(&[("z", cell(0, 1, 0, 0, 0))]);
    // Old path would fold cut_naive as a named row:
    let old = fold_breakdown(std::slice::from_ref(&cut_naive), 10, None);
    assert_eq!(old.rows[0].0, "z");
    assert!(!old.daily_tail_folded);

    let projected = apply_day_identity(&identity, &cut_naive);
    let fold = fold_breakdown(&[projected], 10, None);
    assert!(fold.rows.is_empty(), "z must not be a named row");
    let other = fold.other.expect("other");
    assert_eq!(other.pageviews, 1);
    assert!(fold.daily_tail_folded);
}
