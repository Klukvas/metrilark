//! The report population against F: without a filter, a cut or a window it
//! is F; with them, each metric at its level (metrics.md «Фильтры»).

use super::*;
use crate::rows::DayTotals;
use crate::types::{BillClass, DeviceType, SourceClass};
use chrono::TimeZone;

fn at(hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, hour, minute, 0).unwrap()
}

fn event(
    visitor: Option<u64>,
    name: &str,
    accepted: DateTime<Utc>,
    path: &str,
    id: &str,
) -> RawEvent {
    RawEvent {
        organization_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
        environment_id: Uuid::from_u128(3),
        generation: 1,
        source_class: SourceClass::PublicBrowser,
        event_id: id.into(),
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
        occurred_at: accepted,
        t_raw: accepted,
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

fn with_utm(mut e: RawEvent, source: &str) -> RawEvent {
    e.utm_source = source.into();
    e
}

fn with_prop(mut e: RawEvent, key: &str, value: &str) -> RawEvent {
    e.properties.insert(key.into(), value.into());
    e
}

fn server(name: &str, accepted: DateTime<Utc>, path: &str, id: &str) -> RawEvent {
    let mut e = event(None, name, accepted, path, id);
    e.source_class = SourceClass::TrustedServer;
    e
}

/// A day with every population: two visitors over three visits, sources
/// and properties, a browser event without visitor, a server event, a bot.
fn mixed_day() -> Vec<RawEvent> {
    let mut bot = event(Some(9), "pageview", at(9, 0), "/bot", "e-bot");
    bot.device_type = DeviceType::Bot;
    vec![
        with_utm(event(Some(1), "pageview", at(10, 0), "/a", "e1"), "google"),
        with_prop(
            event(Some(1), "signup", at(10, 5), "/a", "e2"),
            "plan",
            "pro",
        ),
        event(Some(1), "pageview", at(10, 10), "/b", "e3"),
        event(Some(1), "pageview", at(12, 0), "/b", "e4"),
        with_utm(event(Some(2), "pageview", at(11, 0), "/c", "e5"), "bing"),
        event(None, "pageview", at(11, 30), "/a", "e6"),
        server("purchase", at(11, 40), "/a", "e7"),
        bot,
    ]
}

const DIMENSIONS: [&str; 7] = [
    "path",
    "name",
    "utm_source",
    "entry_path",
    "exit_path",
    "browser",
    "prop:plan",
];

/// F's cells of one dimension merged over source classes, as a population
/// row reads them (a server cell's events are `server_events`).
fn f_cells(build: &DayBuild, dimension: &str) -> BTreeMap<String, PopulationCell> {
    let mut out: BTreeMap<String, PopulationCell> = BTreeMap::new();
    for row in build.agg_dim.iter().filter(|r| r.dimension == dimension) {
        let cell = out.entry(row.value.clone()).or_default();
        match row.source_class {
            SourceClass::TrustedServer => cell.server_events += row.events + row.pageviews,
            SourceClass::PublicBrowser => {
                cell.pageviews += row.pageviews;
                cell.events += row.events;
                cell.visits += row.visits;
                cell.visit_pageviews += row.visit_pageviews;
                cell.bounces += row.bounces;
                cell.duration_us += row.duration_us;
                cell.visitors += row.visitor_days;
            }
        }
    }
    out
}

#[test]
fn without_a_filter_the_population_is_f() {
    let events = mixed_day();
    let build = build_day(
        &events,
        SourceCursor {
            epoch: 1,
            txid: 1,
            seq: 1,
        },
        at(23, 0),
    );
    let population = DayPopulation::new(&events, None, &Unfiltered);
    let one = population.fold(PopulationWindow::default(), &RowRule::one(), &[]);
    let expected = DayTotals::from_agg_day(build.agg_day.as_ref().expect("agg_day"));
    assert_eq!(one.cells[""].totals(), expected);
    for dimension in DIMENSIONS {
        let rows = population.fold(
            PopulationWindow::default(),
            &population.rows_by(dimension),
            &[],
        );
        assert_eq!(rows.cells, f_cells(&build, dimension), "{dimension}");
        assert!(!rows.has_tail, "{dimension}");
    }
}

/// Filter on one dimension: positive `is` or negative `is_not` of `value`.
struct Is {
    dimension: &'static str,
    value: &'static str,
    negated: bool,
}

impl PopulationFilter for Is {
    fn positive(&self, event: &DayEvent<'_>) -> bool {
        self.negated || event.value(self.dimension) == self.value
    }

    fn negative(&self, event: &DayEvent<'_>) -> bool {
        self.negated && event.value(self.dimension) == self.value
    }
}

fn one(events: &[RawEvent], filter: &dyn PopulationFilter) -> DayTotals {
    DayPopulation::new(events, None, filter)
        .fold(PopulationWindow::default(), &RowRule::one(), &[])
        .cells
        .get("")
        .map(PopulationCell::totals)
        .unwrap_or_default()
}

#[test]
fn an_event_filter_counts_events_and_takes_whole_visits_and_visitor_days() {
    let totals = one(
        &mixed_day(),
        &Is {
            dimension: "path",
            value: "/a",
            negated: false,
        },
    );
    // Events on /a: two browser events of visitor 1, one without visitor,
    // the server event; the visit of e1–e3 whole; visitor-day 1 whole.
    assert_eq!(totals.pageviews, 2);
    assert_eq!(totals.events, 1);
    assert_eq!(totals.server_events, 1);
    assert_eq!(totals.visits, 1);
    assert_eq!(totals.visit_pageviews, 2);
    assert_eq!(totals.visitors, 1);
    assert_eq!(totals.duration_us, 600_000_000);
}

#[test]
fn a_negative_filter_excludes_any_visit_or_visitor_day_with_a_match() {
    let totals = one(
        &mixed_day(),
        &Is {
            dimension: "path",
            value: "/b",
            negated: true,
        },
    );
    // Events not on /b: e1, e2, e5, e6, e7. Visits without /b: only the
    // visit of visitor 2; visitor-days without /b: only visitor 2.
    assert_eq!(totals.pageviews, 3);
    assert_eq!(totals.events, 1);
    assert_eq!(totals.server_events, 1);
    assert_eq!(totals.visits, 1);
    assert_eq!(totals.visitors, 1);
    let positive = one(
        &mixed_day(),
        &Is {
            dimension: "path",
            value: "/b",
            negated: false,
        },
    );
    // `is X` + `is_not X` is the whole population of each level.
    let whole = one(&mixed_day(), &Unfiltered);
    assert_eq!(positive.visits + totals.visits, whole.visits);
    assert_eq!(positive.visitors + totals.visitors, whole.visitors);
    assert_eq!(positive.pageviews + totals.pageviews, whole.pageviews);
}

#[test]
fn a_visit_filter_reads_the_visit_value_and_an_outside_event_its_own() {
    let totals = one(
        &mixed_day(),
        &Is {
            dimension: "utm_source",
            value: "google",
            negated: false,
        },
    );
    // The first visit of visitor 1 (e1–e3) carries google; its later visit
    // (e4) has no source, and the visitor-day is taken whole.
    assert_eq!(totals.pageviews, 2);
    assert_eq!(totals.events, 1);
    assert_eq!(totals.visits, 1);
    assert_eq!(totals.visitors, 1);
    assert_eq!(totals.server_events, 0);
}

/// metrics.md «Разбивки и дневной хвост», golden 54: a cut visit is filtered
/// by its cut value, its row is the whole day's value.
#[test]
fn a_cut_keeps_the_whole_day_row_and_filters_by_the_cut_value() {
    let events = vec![
        event(Some(1), "pageview", at(10, 50), "/early", "a1"),
        event(Some(1), "pageview", at(11, 10), "/late", "a2"),
    ];
    let early = Is {
        dimension: "exit_path",
        value: "/early",
        negated: false,
    };
    let population = DayPopulation::new(&events, Some(at(11, 0)), &early);
    let rows = population.fold(
        PopulationWindow::default(),
        &population.rows_by("exit_path"),
        &[],
    );
    assert_eq!(rows.cells.keys().collect::<Vec<_>>(), ["/late"]);
    assert_eq!(rows.cells["/late"].pageviews, 1);
    assert_eq!(rows.cells["/late"].visits, 1);
    let late = Is {
        dimension: "exit_path",
        value: "/late",
        negated: false,
    };
    let population = DayPopulation::new(&events, Some(at(11, 0)), &late);
    let rows = population.fold(PopulationWindow::default(), &RowRule::one(), &[]);
    assert!(rows.cells.is_empty());
}

#[test]
fn rows_fold_the_whole_day_tail_and_goals_count_by_row() {
    let mut events: Vec<RawEvent> = (0..1001)
        .map(|i| {
            with_prop(
                event(None, "pageview", at(12, 0), "/", &format!("t{i:04}")),
                "variant",
                &format!("a{i:04}"),
            )
        })
        .collect();
    events.push(with_prop(
        event(Some(1), "signup", at(10, 0), "/", "z1"),
        "variant",
        "a1000",
    ));
    let population = DayPopulation::new(&events, None, &Unfiltered);
    let rows = population.rows_by("prop:variant");
    assert!(rows.has_tail());
    let signup = |e: &RawEvent| e.name == "signup";
    let folded = population.fold(PopulationWindow::default(), &rows, &[&signup]);
    // a1000 has two events and ranks first; a0999 is the 1001st value.
    assert_eq!(folded.cells["a1000"].pageviews, 1);
    assert_eq!(folded.cells["a1000"].events, 1);
    assert_eq!(folded.cells[OTHER].pageviews, 1);
    assert_eq!(folded.goals["a1000"][0].goal_events, 1);
    assert_eq!(folded.goals["a1000"][0].converted, 1);
    assert!(folded.has_tail);
}

#[test]
fn a_window_takes_its_events_visits_by_first_event_and_its_own_visitors() {
    let events = mixed_day();
    let population = DayPopulation::new(&events, None, &Unfiltered);
    let window = PopulationWindow {
        from: Some(at(10, 0)),
        before: Some(at(11, 0)),
    };
    let totals = population.fold(window, &RowRule::one(), &[]).cells[""].totals();
    assert_eq!(totals.pageviews, 2);
    assert_eq!(totals.events, 1);
    assert_eq!(totals.visits, 1);
    assert_eq!(totals.visitors, 1);
    let buckets = population.buckets();
    let visits: u64 = buckets.values().map(|cell| cell.visits).sum();
    assert_eq!(visits, 3);
    assert_eq!(buckets[&at(10, 0)].visits, 1);
    assert_eq!(population.accepted_visitors(window), BTreeSet::from([1]));
}
