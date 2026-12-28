use super::*;
use crate::types::{BillClass, DeviceType, SourceClass};
use chrono::TimeZone;

fn raw(
    visitor: Option<u64>,
    name: &str,
    accepted: DateTime<Utc>,
    occurred: DateTime<Utc>,
    path: &str,
    event_id: &str,
) -> RawEvent {
    RawEvent {
        organization_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
        environment_id: Uuid::from_u128(3),
        generation: 1,
        source_class: SourceClass::PublicBrowser,
        event_id: event_id.into(),
        accepted_at: accepted,
        analytic_date: accepted.date_naive(),
        project_tz: "UTC".into(),
        batch_index: 0,
        journal_txid: 1,
        journal_seq: 1,
        ver: 1,
        mapping_v: 1,
        schema_version: 1,
        cleaner_version: 1,
        config_version: 1,
        visitor_id: visitor,
        name: name.into(),
        occurred_at: occurred,
        t_raw: occurred,
        late: false,
        clock_skew: false,
        host: "example.com".into(),
        path: path.into(),
        referrer_host: String::new(),
        referrer_source: String::new(),
        utm_source: String::new(),
        utm_medium: String::new(),
        utm_campaign: String::new(),
        utm_term: String::new(),
        utm_content: String::new(),
        r#ref: String::new(),
        browser: "Safari".into(),
        os: "macOS".into(),
        browser_major: 18,
        os_major: 14,
        device_type: DeviceType::Desktop,
        properties: BTreeMap::new(),
        redacted_rules: BTreeMap::new(),
        redacted_keys: BTreeMap::new(),
        removed_keys: Vec::new(),
        has_business_key: false,
        bill_class: BillClass::Billable,
        pageview_id: String::new(),
        engaged_ms: 0,
    }
}

fn source() -> SourceCursor {
    SourceCursor {
        epoch: 1,
        txid: 1,
        seq: 1,
    }
}

fn overview_metric_u64(golden: &serde_json::Value, key: &str) -> u64 {
    golden["expected"]["reports"][0]["response"]["data"]["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .find(|m| m["key"] == key)
        .and_then(|m| m["value"].as_u64())
        .unwrap_or_else(|| panic!("missing metric {key}"))
}

#[test]
fn fixture_01_basic_counters() {
    // Daily totals from docs/contracts/fixtures/golden/01-basic-counters.json.
    let golden: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../docs/contracts/fixtures/golden/01-basic-counters.json"
    ))
    .expect("golden 01");
    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let events = vec![
        raw(
            Some(1),
            "pageview",
            t0,
            t0 - Duration::seconds(2),
            "/",
            "e1",
        ),
        raw(
            Some(1),
            "pageview",
            t0 + Duration::minutes(2),
            t0 + Duration::minutes(2) - Duration::seconds(2),
            "/pricing",
            "e2",
        ),
        raw(
            Some(1),
            "pageview",
            t0 + Duration::minutes(4),
            t0 + Duration::minutes(4) - Duration::seconds(2),
            "/docs",
            "e3",
        ),
    ];
    let day = build_day(&events, source(), t0);
    let agg = day.agg_day.expect("marker");
    assert_eq!(agg.visitors, overview_metric_u64(&golden, "visitors"));
    assert_eq!(agg.visits, overview_metric_u64(&golden, "visits"));
    assert_eq!(agg.pageviews, overview_metric_u64(&golden, "pageviews"));
    assert_eq!(
        agg.duration_us,
        overview_metric_u64(&golden, "visit_duration") * 1_000_000
    );
    assert_eq!(day.visits[0].entry_path, "/");
    assert_eq!(day.visits[0].exit_path, "/docs");
    let path_rows: Vec<_> = day
        .agg_dim
        .iter()
        .filter(|r| r.dimension == "path")
        .collect();
    assert_eq!(path_rows.len(), 3);
    assert!(
        day.agg_15m
            .iter()
            .any(|b| b.pageviews == 3 && b.visits == 1)
    );
}

#[test]
fn fixture_02_visit_timeout_boundary() {
    // Daily visits from docs/contracts/fixtures/golden/02-visit-timeout.json.
    let golden: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../docs/contracts/fixtures/golden/02-visit-timeout.json"
    ))
    .expect("golden 02");
    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let mut a = raw(Some(1), "pageview", t0, t0, "/", "a");
    let mut b = raw(
        Some(1),
        "pageview",
        t0 + Duration::minutes(30),
        t0 + Duration::minutes(30),
        "/b",
        "b",
    );
    let mut c = raw(
        Some(1),
        "pageview",
        t0 + Duration::minutes(60) + Duration::seconds(1),
        t0 + Duration::minutes(60) + Duration::seconds(1),
        "/c",
        "c",
    );
    a.t_raw = t0;
    b.t_raw = t0 + Duration::minutes(30);
    c.t_raw = t0 + Duration::minutes(60) + Duration::seconds(1);
    // Fixture 02 has 4 pageviews / 2 visits; the gap case here covers the
    // 30-minute visit split (visits=2). Full 4-event timeline is golden visits.
    let day = build_day(&[a, b, c], source(), t0);
    assert_eq!(
        day.agg_day.unwrap().visits,
        overview_metric_u64(&golden, "visits")
    );
}

#[test]
fn fixture_16_populations() {
    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let mut bot = raw(Some(9), "pageview", t0, t0, "/", "bot");
    bot.device_type = DeviceType::Bot;
    bot.bill_class = BillClass::Bot;
    let no_vis = raw(None, "pageview", t0, t0, "/x", "nv");
    let mut server = raw(None, "purchase", t0, t0, "", "sv");
    server.source_class = SourceClass::TrustedServer;
    let ok = raw(Some(1), "pageview", t0, t0, "/", "ok");
    let day = build_day(&[bot, no_vis, server, ok], source(), t0);
    let agg = day.agg_day.unwrap();
    assert_eq!(agg.visitors, 1);
    assert_eq!(agg.visits, 1);
    assert_eq!(agg.pageviews, 2); // ok + no_visitor
    assert_eq!(agg.server_events, 1);
    assert!(
        day.diag
            .iter()
            .any(|d| d.kind == "bot_events" && d.value == 1)
    );
    assert!(
        day.diag
            .iter()
            .any(|d| d.kind == "no_visitor_events" && d.value == 1)
    );
}

#[test]
fn fixture_09_multiple_tabs_one_visit() {
    // Same visitor, interleaved tabs → one visit (metrics.md case 09).
    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let events = vec![
        raw(Some(1), "pageview", t0, t0, "/", "t1"),
        raw(
            Some(1),
            "pageview",
            t0 + Duration::seconds(30),
            t0 + Duration::seconds(30),
            "/a",
            "t2",
        ),
        raw(
            Some(1),
            "pageview",
            t0 + Duration::seconds(60),
            t0 + Duration::seconds(60),
            "/b",
            "t3",
        ),
    ];
    let day = build_day(&events, source(), t0);
    let agg = day.agg_day.unwrap();
    assert_eq!(agg.visitors, 1);
    assert_eq!(agg.visits, 1);
    assert_eq!(agg.pageviews, 3);
}

#[test]
fn fixture_15_teff_monotonic_and_day_clamp() {
    // clock_skew uses accepted_at as t_raw; t_eff is nondecreasing.
    let day_start = Utc.with_ymd_and_hms(2026, 11, 11, 0, 0, 0).unwrap();
    let a_at = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let mut skew = raw(Some(1), "pageview", a_at, day_start, "/", "s1");
    skew.clock_skew = true;
    skew.t_raw = a_at; // mapping rule on clock_skew
    let mut late = raw(
        Some(1),
        "pageview",
        a_at + Duration::minutes(1),
        a_at - Duration::hours(2),
        "/x",
        "s2",
    );
    // clamp would have set t_raw ≥ day_start and ≤ accepted; use day_start here.
    late.t_raw = day_start.max(a_at + Duration::minutes(1) - Duration::minutes(15));
    let day = build_day(&[skew, late], source(), a_at);
    assert_eq!(day.visits.len(), 1);
    assert!(day.visits[0].t_last >= day.visits[0].t_first);
    assert_eq!(day.agg_day.unwrap().visits, 1);
}

/// Smoke F: same in-memory set → identical `build_day` aggregates.
/// End-to-end Query raw path (== F) is `processing/tests/report_raw_e3_live.rs`.
#[test]
fn e3_raw_day_numbers_equal_build_day_aggregates() {
    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let events = vec![
        raw(Some(1), "pageview", t0, t0, "/", "e1"),
        raw(
            Some(1),
            "pageview",
            t0 + Duration::minutes(2),
            t0 + Duration::minutes(2),
            "/pricing",
            "e2",
        ),
        raw(Some(2), "click", t0, t0, "", "e3"),
    ];
    let day = build_day(&events, source(), t0);
    let agg = day.agg_day.expect("marker");
    // Same input → same F output (shared crate; query raw path calls this F).
    let again = build_day(&events, source(), t0);
    assert_eq!(again.agg_day.expect("marker"), agg);
    assert_eq!(agg.visitors, 2);
    assert_eq!(agg.visits, 2);
    assert_eq!(agg.pageviews, 2);
    assert_eq!(agg.events, 1);
    let totals = crate::rows::DayTotals::from_agg_day(&agg);
    assert_eq!(totals.visitors, agg.visitors);
    assert_eq!(totals.pageviews, agg.pageviews);
}

#[test]
fn strip_deleted_key_removes_maps() {
    let mut e = raw(
        Some(1),
        "pageview",
        Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap(),
        Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap(),
        "/",
        "e",
    );
    e.properties.insert("secret".into(), "x".into());
    e.properties.insert("ok".into(), "y".into());
    e.redacted_keys.insert("secret".into(), 1);
    e.removed_keys = vec!["secret".into(), "ok".into()];
    let deleted: BTreeSet<&str> = ["secret"].into_iter().collect();
    let got = strip_deleted_keys(e, &deleted);
    assert!(!got.properties.contains_key("secret"));
    assert!(got.properties.contains_key("ok"));
    assert!(!got.redacted_keys.contains_key("secret"));
    assert_eq!(got.removed_keys, vec!["ok".to_string()]);
}

/// Property seed 30709 (3-07 S6): a browser pageview without visitor and
/// a server event sit outside every visit, yet rows + `other` of a visit
/// dimension sum to `overview`: each carries its own value, the server
/// one only ranks it (`entry_path` has none: the null row).
#[test]
fn events_outside_visits_keep_their_own_visit_dimension_value() {
    let at = Utc.with_ymd_and_hms(2026, 10, 22, 19, 2, 12).unwrap();
    let mut visit = raw(Some(7), "pageview", at, at, "/", "v");
    visit.referrer_source = "search.example".into();
    let mut no_visitor = raw(None, "pageview", at, at, "/noip", "n");
    no_visitor.referrer_source = "news.example".into();
    let mut server = raw(None, "purchase", at, at, "", "s");
    server.source_class = SourceClass::TrustedServer;
    let day = build_day(&[visit, no_visitor, server], source(), at);
    let cells = |dim: &str| -> Vec<(SourceClass, String, u64, u64, u64)> {
        day.agg_dim
            .iter()
            .filter(|r| r.dimension == dim)
            .map(|r| {
                (
                    r.source_class,
                    r.value.clone(),
                    r.pageviews,
                    r.events,
                    r.visits,
                )
            })
            .collect()
    };
    let browser = SourceClass::PublicBrowser;
    let trusted = SourceClass::TrustedServer;
    assert_eq!(
        cells("referrer_source"),
        vec![
            (browser, "news.example".into(), 1, 0, 0),
            (browser, "search.example".into(), 1, 0, 1),
            (trusted, String::new(), 0, 1, 0),
        ]
    );
    assert_eq!(
        cells("entry_path"),
        vec![
            (browser, String::new(), 1, 0, 0),
            (browser, "/".into(), 1, 0, 1),
            (trusted, String::new(), 0, 1, 0),
        ]
    );
}

/// Golden-52 shape: full-day top-K folds `z` into `(other)`; a cut before the
/// late a* burst must keep that identity while counting only pre-cut events.
/// Ranking the cut stream alone wrongly keeps `z` named — that is the S4 bug.
#[test]
fn until_cut_uses_full_day_dim_kept_not_cut_ranking() {
    let early = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let late = Utc.with_ymd_and_hms(2026, 11, 11, 12, 0, 0).unwrap();
    let cut = Utc.with_ymd_and_hms(2026, 11, 11, 11, 0, 0).unwrap();
    let dim = "prop:variant";

    let mut z = raw(None, "pageview", early, early, "/", "z");
    z.properties.insert("variant".into(), "z".into());

    let mut full = vec![z.clone()];
    for i in 0..PROP_CAP {
        let mut e = raw(None, "pageview", late, late, "/", &format!("a{i:04}"));
        e.properties.insert("variant".into(), format!("a{i:04}"));
        full.push(e);
    }

    let full_day = build_day(&full, source(), late);
    assert!(dim_has_other(&full_day.agg_dim, dim));
    let kept = named_dim_values(&full_day.agg_dim, dim);
    assert!(!kept.contains("z"), "full day must fold z into (other)");
    assert_eq!(kept.len(), PROP_CAP);

    let cut_events: Vec<_> = full
        .iter()
        .filter(|e| e.accepted_at < cut)
        .cloned()
        .collect();
    assert_eq!(cut_events.len(), 1);

    // Old approach: one build_day on the cut stream — z stays named.
    let naive = build_day(&cut_events, source(), cut);
    let naive_named = named_dim_values(&naive.agg_dim, dim);
    assert!(
        naive_named.contains("z"),
        "cut-only ranking keeps z; this assertion documents the pre-fix bug"
    );
    assert!(!dim_has_other(&naive.agg_dim, dim));

    let mut forced = BTreeMap::new();
    forced.insert(dim.to_string(), kept);
    let fixed = build_day_with_dim_kept(&cut_events, source(), cut, &forced);
    assert!(
        !named_dim_values(&fixed.agg_dim, dim).contains("z"),
        "forced full-day kept must fold z into (other)"
    );
    let other_pv: u64 = fixed
        .agg_dim
        .iter()
        .filter(|r| r.dimension == dim && r.value == OTHER)
        .map(|r| r.pageviews)
        .sum();
    assert_eq!(other_pv, 1, "cut metrics only: the early z pageview");
}

/// 3-10 S10d: a custom event on a page is a visitor-day of the path cell,
/// but not a pageview visitor-day — the pageview goal's conversion.
#[test]
fn path_cell_counts_pageview_visitor_days_apart_from_other_events() {
    let t0 = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let events = vec![
        raw(Some(1), "pageview", t0, t0, "/", "e1"),
        raw(
            Some(1),
            "click",
            t0 + Duration::minutes(1),
            t0,
            "/pricing",
            "e2",
        ),
        raw(Some(2), "pageview", t0, t0, "/pricing", "e3"),
        raw(
            Some(2),
            "click",
            t0 + Duration::minutes(1),
            t0,
            "/pricing",
            "e4",
        ),
    ];
    let day = build_day(&events, source(), t0);
    let cell = |dimension: &str, value: &str| {
        day.agg_dim
            .iter()
            .find(|r| r.dimension == dimension && r.value == value)
            .unwrap_or_else(|| panic!("{dimension} {value}"))
            .clone()
    };
    let pricing = cell("path", "/pricing");
    assert_eq!((pricing.pageviews, pricing.events), (1, 2));
    assert_eq!(pricing.visitor_days, 2);
    assert_eq!(pricing.pageview_visitor_days, 1);
    let click = cell("name", "click");
    assert_eq!((click.visitor_days, click.pageview_visitor_days), (2, 0));
    // A visit dimension: a visitor-day with a pageview in a visit of the value.
    let entry = cell("entry_path", "/");
    assert_eq!((entry.visitor_days, entry.pageview_visitor_days), (1, 1));
}

fn signal(visitor: Option<u64>, accepted: DateTime<Utc>, of: &str, engaged_ms: u32) -> RawEvent {
    RawEvent {
        pageview_id: of.into(),
        engaged_ms,
        bill_class: BillClass::Diagnostic,
        ..raw(
            visitor,
            "engagement",
            accepted,
            accepted,
            "",
            &format!("signal-{of}-{engaged_ms}"),
        )
    }
}

/// ADR-0011: the tail of a day's top-K keeps its engaged time, so `(other)`
/// is exact like the other event-level counters; a row past the ingestion cap
/// is clamped.
#[test]
fn time_on_page_of_the_folded_tail_is_exact_and_clamped() {
    let at = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let events = vec![
        raw(Some(1), "pageview", at, at, "/kept", "kept"),
        raw(Some(1), "pageview", at, at, "/tail-a", "tail-a"),
        raw(Some(1), "pageview", at, at, "/tail-b", "tail-b"),
        raw(Some(1), "pageview", at, at, "/tail-c", "tail-c"),
        signal(Some(1), at, "kept", 5_000),
        signal(Some(1), at, "tail-a", 1_500),
        signal(Some(1), at, "tail-b", u32::MAX),
        signal(Some(2), at, "tail-c", 9_000),
    ];
    let kept = BTreeMap::from([("path".to_owned(), BTreeSet::from(["/kept".to_owned()]))]);
    let day = build_day_with_dim_kept(&events, source(), at, &kept);
    let cell = |value: &str| {
        let row = day
            .agg_dim
            .iter()
            .find(|row| row.dimension == "path" && row.value == value)
            .expect("path cell");
        (row.pageviews, row.engaged_ms, row.engaged_pageviews)
    };
    assert_eq!(cell("/kept"), (1, 5_000, 1));
    // `tail-c` was reported by another visitor-day: no report at all.
    assert_eq!(cell(OTHER), (3, 1_500 + MAX_ENGAGED_MS, 2));
    let by_visit: u64 = day
        .agg_dim
        .iter()
        .filter(|row| row.dimension == "browser")
        .map(|row| row.engaged_ms)
        .sum();
    assert_eq!(by_visit, 6_500 + MAX_ENGAGED_MS, "a visit dimension too");
    assert!(day.agg_dim.iter().all(|row| row.value != "engagement"));
}
