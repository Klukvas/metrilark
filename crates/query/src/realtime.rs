//! `getRealtimeReport` (metrics.md «Realtime»; 3-10 S6): 30 whole UTC
//! minutes before the watermark — pageviews per minute, top-10 pages and
//! top-10 sources of the events' visits. Only per-minute aggregates by page
//! and by source leave this module (privacy.md «Отчёты и выдача»).
//!
//! The handler reads the window's metric pageviews (`realtime_window.ch.sql`)
//! and the visitor-day events of their visitors up to the watermark
//! (`realtime_visitors.ch.sql`); [`realtime_data`] does the rest, the same
//! function the golden harness runs.

use crate::breakdown_goal::{VisitMismatch, visit_runs};
use crate::gaps::{GapReason, Interval, covers, data_gaps_json, select_for_report};
use chrono::{DateTime, Duration, DurationRound, NaiveDate, SecondsFormat, Utc};
use metrilark_metrics::{
    RawEvent, SourceClass, SourceCursor, build_day, is_metric_event, is_pageview_event,
};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Whole minutes of the window.
pub const WINDOW_MINUTES: i64 = 30;
/// Rows of `pages` and of `sources`.
pub const TOP_ROWS: usize = 10;

/// The window `[from, to)`: `to` is the start of the minute holding the
/// watermark; without one `from = to` = the start of the minute of `now`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RealtimeWindow {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
}

impl RealtimeWindow {
    pub fn interval(&self) -> Interval {
        Interval {
            start: self.from,
            end: self.to,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.from >= self.to
    }
}

fn minute_start(at: DateTime<Utc>) -> DateTime<Utc> {
    at.duration_trunc(Duration::minutes(1)).unwrap_or(at)
}

pub fn realtime_window(
    processed_until: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> RealtimeWindow {
    match processed_until {
        Some(watermark) => {
            let to = minute_start(watermark);
            RealtimeWindow {
                from: to - Duration::minutes(WINDOW_MINUTES),
                to,
            }
        }
        None => {
            let to = minute_start(now);
            RealtimeWindow { from: to, to }
        }
    }
}

/// A pageview of the realtime population: as the `pageviews` metric —
/// browser `pageview`, no bot, no diagnostic, events without a visitor in.
pub fn counts_in_realtime(event: &RawEvent) -> bool {
    is_metric_event(event) && is_pageview_event(event)
}

/// Analytic dates the window's events can carry, by UTC date ± 1: every
/// project zone is within 14 h of UTC, so the local date of an instant is
/// its UTC date, the day before or the day after. Only prunes partitions;
/// the instants select.
pub fn window_analytic_dates(window: RealtimeWindow) -> (NaiveDate, NaiveDate) {
    (
        (window.from - Duration::days(1)).date_naive(),
        (window.to + Duration::days(1)).date_naive(),
    )
}

/// `referrer_source` of the visit of every browser event with a visitor,
/// by `event_id`: F's visits of each visitor-day (a visit never crosses
/// the analytic day), so the source is the first pageview's of the visit.
fn visit_sources(visitor_events: Vec<RawEvent>) -> Result<HashMap<String, String>, VisitMismatch> {
    let mut by_day: BTreeMap<NaiveDate, Vec<RawEvent>> = BTreeMap::new();
    for event in visitor_events {
        by_day.entry(event.analytic_date).or_default().push(event);
    }
    let source = SourceCursor {
        epoch: 0,
        txid: 0,
        seq: 0,
    };
    let mut sources = HashMap::new();
    for events in by_day.values() {
        let built = build_day(events, source, DateTime::<Utc>::UNIX_EPOCH);
        let mut by_visitor: BTreeMap<u64, Vec<&RawEvent>> = BTreeMap::new();
        for event in events.iter().filter(|e| is_metric_event(e)) {
            if let (SourceClass::PublicBrowser, Some(visitor)) =
                (event.source_class, event.visitor_id)
            {
                by_visitor.entry(visitor).or_default().push(event);
            }
        }
        for (visit, run) in visit_runs(by_visitor, &built.visits)? {
            for event in run {
                sources.insert(event.event_id.clone(), visit.referrer_source.clone());
            }
        }
    }
    Ok(sources)
}

fn instant(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn top<K: Ord + Clone>(counts: BTreeMap<Option<K>, u64>) -> Vec<(Option<K>, u64)> {
    let mut rows: Vec<(Option<K>, u64)> = counts.into_iter().collect();
    // pageviews desc; at equal pageviews the key bytewise asc, null last.
    rows.sort_by(|a, b| {
        (Reverse(a.1), a.0.is_none(), &a.0).cmp(&(Reverse(b.1), b.0.is_none(), &b.0))
    });
    rows.truncate(TOP_ROWS);
    rows
}

/// `window`, `minutes`, `pages`, `sources` and `data_gaps` of the report.
///
/// `window_events`: the window's browser pageviews; `visitor_events`: the
/// visitor-day events of their visitors before `window.to`; `gaps`: the
/// environment's merged gaps. A minute wholly in gaps is null
/// `data_unavailable` and its events count nowhere: `pages` and `sources`
/// rank the available part of the window (OpenAPI `RealtimeReport`), so
/// the rows never sum above the minutes.
pub fn realtime_data(
    window: RealtimeWindow,
    window_events: &[RawEvent],
    visitor_events: Vec<RawEvent>,
    gaps: &[(DateTime<Utc>, DateTime<Utc>, GapReason)],
) -> Result<Value, VisitMismatch> {
    let window_json = json!({"from": instant(window.from), "to": instant(window.to)});
    if window.is_empty() {
        return Ok(json!({
            "window": window_json,
            "minutes": [],
            "pages": [],
            "sources": [],
            "data_gaps": [],
        }));
    }
    let sources_of = visit_sources(visitor_events)?;
    let covered: BTreeSet<DateTime<Utc>> = (0..WINDOW_MINUTES)
        .map(|index| window.from + Duration::minutes(index))
        .filter(|minute| {
            let interval = Interval {
                start: *minute,
                end: *minute + Duration::minutes(1),
            };
            covers(interval, gaps)
        })
        .collect();
    let mut minutes: BTreeMap<DateTime<Utc>, u64> = BTreeMap::new();
    let mut pages: BTreeMap<Option<String>, u64> = BTreeMap::new();
    let mut sources: BTreeMap<Option<String>, u64> = BTreeMap::new();
    for event in window_events.iter().filter(|e| counts_in_realtime(e)) {
        let minute = minute_start(event.accepted_at);
        if event.accepted_at < window.from
            || event.accepted_at >= window.to
            || covered.contains(&minute)
        {
            continue;
        }
        let source = match event.visitor_id {
            Some(_) => sources_of
                .get(&event.event_id)
                .cloned()
                .ok_or(VisitMismatch)?,
            None => event.referrer_source.clone(),
        };
        *minutes.entry(minute).or_default() += 1;
        *pages.entry(Some(event.path.clone())).or_default() += 1;
        *sources
            .entry(Some(source).filter(|s| !s.is_empty()))
            .or_default() += 1;
    }
    let minutes: Vec<Value> = (0..WINDOW_MINUTES)
        .map(|index| window.from + Duration::minutes(index))
        .map(|minute| {
            if covered.contains(&minute) {
                json!({"minute": instant(minute), "pageviews": null, "reason": "data_unavailable"})
            } else {
                json!({"minute": instant(minute), "pageviews": minutes.get(&minute).copied().unwrap_or(0)})
            }
        })
        .collect();
    let pages: Vec<Value> = top(pages)
        .into_iter()
        .map(|(path, pageviews)| json!({"path": path, "pageviews": pageviews}))
        .collect();
    let sources: Vec<Value> = top(sources)
        .into_iter()
        .map(|(source, pageviews)| json!({"referrer_source": source, "pageviews": pageviews}))
        .collect();
    let data_gaps = data_gaps_json(&select_for_report(gaps, window.interval(), None));
    Ok(json!({
        "window": window_json,
        "minutes": minutes,
        "pages": pages,
        "sources": sources,
        "data_gaps": data_gaps,
    }))
}
