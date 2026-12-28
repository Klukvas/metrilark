//! The report population of one analytic day (metrics.md «Фильтры»,
//! «Разбивки и дневной хвост»): F's own visits of the day, a population
//! filter applied at the level of each metric, and rows by v′.
//!
//! - Event level (`pageviews`, `events`, `server_events`, `goal_events`,
//!   `time_on_page`): the events that pass the filter.
//! - Visit level: the visits with a passing event and no event that hits a
//!   negative group, with all their events.
//! - Visitor-day level (`visitors`, conversion): the same over the
//!   visitor's events of the day.
//!
//! The filter reads the values of the events it counts — a visit dimension
//! from the visit as cut by `before` (the report's `until` or `now`). A row
//! (v′) reads the value of the whole stored day and its daily top-K, so a
//! cut never changes which row an event belongs to. Without a filter, a
//! cut or a window the rows equal F's `agg_dim` cells and the one row
//! F's `agg_day` (asserted in tests): this is F with a predicate, not a
//! second F.

use super::agg_day::floor_15m;
use super::agg_dim::{prop_cardinality_skipped, ranked_kept, value_counts};
use super::dims::{
    DimKind, dim_meta, event_dim_value, is_metric_event, own_visit_dim_value, visit_dim_value,
};
use super::engagement::{Engagement, EngagementIndex};
use super::visits::{duration_us, is_bounce, pageviews_in, sessionize};
use super::{OTHER, OwnedVisit};
use crate::rows::DayTotals;
use crate::types::{RawEvent, SourceClass};
use chrono::{DateTime, Utc};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// One metric event of the day as a population filter reads it.
#[derive(Debug)]
pub struct DayEvent<'a> {
    raw: &'a RawEvent,
    visit: Option<&'a OwnedVisit<'a>>,
}

impl<'a> DayEvent<'a> {
    pub fn raw(&self) -> &'a RawEvent {
        self.raw
    }

    /// The event's value of `dimension`, `""` for null: its own for an
    /// event dimension; its visit's for a visit dimension, or its own
    /// outside any visit (`entry_path` / `exit_path` none).
    pub fn value(&self, dimension: &str) -> String {
        match (dim_meta(dimension).0, self.visit) {
            (DimKind::Event, _) => event_dim_value(self.raw, dimension).unwrap_or_default(),
            (DimKind::Visit, Some(visit)) => visit_dim_value(visit, dimension),
            (DimKind::Visit, None) => own_visit_dim_value(self.raw, dimension),
        }
    }
}

/// The groups of a report filter, as two questions about one event.
pub trait PopulationFilter {
    /// Every positive group (`is`, `contains`) matches the event; true
    /// without positive groups.
    fn positive(&self, event: &DayEvent<'_>) -> bool;
    /// The positive counterpart of some negative group (`is_not`,
    /// `not_contains`) matches the event.
    fn negative(&self, event: &DayEvent<'_>) -> bool;
}

/// No filter: every event passes.
#[derive(Debug, Clone, Copy)]
pub struct Unfiltered;

impl PopulationFilter for Unfiltered {
    fn positive(&self, _: &DayEvent<'_>) -> bool {
        true
    }

    fn negative(&self, _: &DayEvent<'_>) -> bool {
        false
    }
}

/// The events a fold counts: accepted in `[from, before)`. A visit counts
/// where its first event is accepted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PopulationWindow {
    pub from: Option<DateTime<Utc>>,
    pub before: Option<DateTime<Utc>>,
}

impl PopulationWindow {
    fn contains(&self, at: DateTime<Utc>) -> bool {
        self.from.is_none_or(|from| at >= from) && self.before.is_none_or(|before| at < before)
    }
}

/// Counters of one row: `agg_day`'s for the single row, an `agg_dim`
/// cell's (both source classes) for a row by v′.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PopulationCell {
    pub pageviews: u64,
    pub events: u64,
    pub server_events: u64,
    pub visits: u64,
    pub visit_pageviews: u64,
    pub bounces: u64,
    pub duration_us: u64,
    pub visitors: u64,
    /// `time_on_page` of the row's pageviews that pass the filter.
    pub engagement: Engagement,
}

impl PopulationCell {
    pub fn totals(&self) -> DayTotals {
        DayTotals {
            visitors: self.visitors,
            visits: self.visits,
            pageviews: self.pageviews,
            events: self.events,
            server_events: self.server_events,
            visit_pageviews: self.visit_pageviews,
            bounces: self.bounces,
            duration_us: self.duration_us,
        }
    }

    fn count_event(&mut self, e: &RawEvent, engagement: &EngagementIndex<'_>) {
        match e.source_class {
            SourceClass::PublicBrowser if e.name == "pageview" => {
                self.pageviews += 1;
                self.engagement.count(engagement.of(e));
            }
            SourceClass::PublicBrowser => self.events += 1,
            SourceClass::TrustedServer => self.server_events += 1,
        }
    }

    fn count_visit(&mut self, visit: &OwnedVisit<'_>) {
        self.visits += 1;
        self.visit_pageviews += u64::from(pageviews_in(visit));
        if is_bounce(visit) {
            self.bounces += 1;
        }
        self.duration_us += duration_us(visit);
    }
}

/// One goal's counts in a row: its events that pass the filter, and the
/// row's visitor-days with a goal event anywhere in the window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PopulationGoal {
    pub goal_events: u64,
    pub converted: u64,
}

/// A goal as a fold counts it: whether one event matches its condition.
pub type GoalMatch<'g> = &'g dyn Fn(&RawEvent) -> bool;

/// The rows of a fold: one row (`""`) or one per v′ of a dimension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowRule {
    dimension: Option<String>,
    kept: HashSet<String>,
    has_tail: bool,
    skipped: bool,
}

impl RowRule {
    /// The single row of an overview.
    pub fn one() -> Self {
        Self {
            dimension: None,
            kept: HashSet::new(),
            has_tail: false,
            skipped: false,
        }
    }

    /// Whether the full day folded values of the dimension into `(other)`.
    pub fn has_tail(&self) -> bool {
        self.has_tail
    }
}

/// A fold's rows: counters and goal counts by row value (`""` = null,
/// `(other)` = the daily tail).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PopulationRows {
    pub cells: BTreeMap<String, PopulationCell>,
    /// Per row, one entry per goal in the order the fold was given them.
    pub goals: BTreeMap<String, Vec<PopulationGoal>>,
    pub has_tail: bool,
}

type EventKey = *const RawEvent;

fn key(e: &RawEvent) -> EventKey {
    std::ptr::from_ref(e)
}

fn visit_index(visits: &[OwnedVisit<'_>]) -> HashMap<EventKey, usize> {
    visits
        .iter()
        .enumerate()
        .flat_map(|(i, visit)| visit.events.iter().map(move |e| (key(e.raw), i)))
        .collect()
}

/// A day's population: the whole stored day (identity of rows) and its
/// events before the cut with their visits and filter verdicts.
#[derive(Debug)]
pub struct DayPopulation<'a> {
    full: Vec<&'a RawEvent>,
    full_visits: Vec<OwnedVisit<'a>>,
    full_visit_of: HashMap<EventKey, usize>,
    cut: Vec<&'a RawEvent>,
    visits: Vec<OwnedVisit<'a>>,
    positive: HashMap<EventKey, bool>,
    negative: HashMap<EventKey, bool>,
    engagement: EngagementIndex<'a>,
}

impl<'a> DayPopulation<'a> {
    /// `events` — the whole analytic day of `events_raw FINAL` (deletion
    /// registry applied); `before` — the side's cut (`until` / `now`).
    pub fn new(
        events: &'a [RawEvent],
        before: Option<DateTime<Utc>>,
        filter: &dyn PopulationFilter,
    ) -> Self {
        let full: Vec<&RawEvent> = events.iter().filter(|e| is_metric_event(e)).collect();
        let full_visits = sessionize(&full);
        let full_visit_of = visit_index(&full_visits);
        let cut: Vec<&RawEvent> = full
            .iter()
            .copied()
            .filter(|e| before.is_none_or(|cut| e.accepted_at < cut))
            .collect();
        let visits = sessionize(&cut);
        let visit_of = visit_index(&visits);
        // A signal is no event of the population: the filter is asked about
        // its pageview, so only the cut applies to it.
        let engagement = EngagementIndex::new(
            events
                .iter()
                .filter(|e| before.is_none_or(|cut| e.accepted_at < cut)),
        );
        let mut positive = HashMap::with_capacity(cut.len());
        let mut negative = HashMap::with_capacity(cut.len());
        for e in &cut {
            let view = DayEvent {
                raw: e,
                visit: visit_of.get(&key(e)).map(|i| &visits[*i]),
            };
            positive.insert(key(e), filter.positive(&view));
            negative.insert(key(e), filter.negative(&view));
        }
        Self {
            full,
            full_visits,
            full_visit_of,
            cut,
            visits,
            positive,
            negative,
            engagement,
        }
    }

    /// Rows by v′ of `dimension`: F's top-K of the whole day (ADR-0006 п. 8).
    pub fn rows_by(&self, dimension: &str) -> RowRule {
        let (kind, cap) = dim_meta(dimension);
        let has_key = !dimension.starts_with("prop:")
            || self
                .full
                .iter()
                .any(|e| e.properties.contains_key(&dimension["prop:".len()..]));
        let skipped = !has_key || prop_cardinality_skipped(&self.full, dimension);
        let counts = value_counts(&self.full, &self.full_visits, dimension, kind);
        let kept = ranked_kept(&counts, cap);
        RowRule {
            dimension: Some(dimension.to_owned()),
            has_tail: !skipped && counts.len() > kept.len(),
            kept,
            skipped,
        }
    }

    fn passes(&self, e: &RawEvent) -> bool {
        self.positive.get(&key(e)).copied().unwrap_or(false)
            && !self.negative.get(&key(e)).copied().unwrap_or(true)
    }

    fn is_positive(&self, e: &RawEvent) -> bool {
        self.positive.get(&key(e)).copied().unwrap_or(false)
    }

    fn is_negative(&self, e: &RawEvent) -> bool {
        self.negative.get(&key(e)).copied().unwrap_or(true)
    }

    /// v′ of a cut event: its value in the whole day, folded by the day's
    /// top-K.
    fn row_of(&self, e: &RawEvent, rows: &RowRule) -> String {
        let Some(dimension) = rows.dimension.as_deref() else {
            return String::new();
        };
        let view = DayEvent {
            raw: e,
            visit: self
                .full_visit_of
                .get(&key(e))
                .map(|i| &self.full_visits[*i]),
        };
        let value = view.value(dimension);
        if rows.kept.contains(&value) {
            value
        } else {
            OTHER.to_owned()
        }
    }

    /// The counters and goal counts of the window by row.
    pub fn fold(
        &self,
        window: PopulationWindow,
        rows: &RowRule,
        goals: &[GoalMatch<'_>],
    ) -> PopulationRows {
        let mut out = PopulationRows {
            has_tail: rows.has_tail,
            ..PopulationRows::default()
        };
        if rows.skipped {
            return out;
        }
        let in_window: Vec<&RawEvent> = self
            .cut
            .iter()
            .copied()
            .filter(|e| window.contains(e.accepted_at))
            .collect();
        for e in in_window.iter().filter(|e| self.passes(e)) {
            let row = self.row_of(e, rows);
            out.cells
                .entry(row.clone())
                .or_default()
                .count_event(e, &self.engagement);
            let counts = goal_counts(&mut out.goals, row, goals.len());
            for (count, goal) in counts.iter_mut().zip(goals) {
                if goal(e) {
                    count.goal_events += 1;
                }
            }
        }
        for visit in self.visits_in(window) {
            for row in self.accepted_rows(visit.events.iter().map(|e| e.raw), rows) {
                out.cells.entry(row).or_default().count_visit(visit);
            }
        }
        for (_, own) in visitor_groups(&in_window) {
            let rows_of_day = self.accepted_rows(own.iter().copied(), rows);
            for row in rows_of_day {
                out.cells.entry(row.clone()).or_default().visitors += 1;
                let counts = goal_counts(&mut out.goals, row, goals.len());
                for (count, goal) in counts.iter_mut().zip(goals) {
                    if own.iter().any(|e| goal(e)) {
                        count.converted += 1;
                    }
                }
            }
        }
        out
    }

    /// The rows a visit or a visitor-day of `events` belongs to: none if
    /// any event hits a negative group, else the v′ of every event that
    /// passes the positive groups.
    fn accepted_rows<'e>(
        &self,
        events: impl Iterator<Item = &'e RawEvent> + Clone,
        rows: &RowRule,
    ) -> BTreeSet<String> {
        if events.clone().any(|e| self.is_negative(e)) {
            return BTreeSet::new();
        }
        events
            .filter(|e| self.is_positive(e))
            .map(|e| self.row_of(e, rows))
            .collect()
    }

    fn visits_in(&self, window: PopulationWindow) -> impl Iterator<Item = &OwnedVisit<'a>> {
        self.visits
            .iter()
            .filter(move |visit| window.contains(visit.events[0].raw.accepted_at))
    }

    /// The single row's counters by 15-minute bucket of `accepted_at` — an
    /// event in its own bucket, a visit in its first event's (`agg_15m`
    /// without visitors).
    pub fn buckets(&self) -> BTreeMap<DateTime<Utc>, PopulationCell> {
        let mut out: BTreeMap<DateTime<Utc>, PopulationCell> = BTreeMap::new();
        for e in self.cut.iter().filter(|e| self.passes(e)) {
            out.entry(floor_15m(e.accepted_at))
                .or_default()
                .count_event(e, &self.engagement);
        }
        let one = RowRule::one();
        for visit in &self.visits {
            let events = visit.events.iter().map(|e| e.raw);
            if !self.accepted_rows(events, &one).is_empty() {
                out.entry(floor_15m(visit.events[0].raw.accepted_at))
                    .or_default()
                    .count_visit(visit);
            }
        }
        out
    }

    /// Visitors whose events of the window make an accepted visitor-day
    /// (the funnel's population, metrics.md «Фильтры»).
    pub fn accepted_visitors(&self, window: PopulationWindow) -> BTreeSet<u64> {
        let in_window: Vec<&RawEvent> = self
            .cut
            .iter()
            .copied()
            .filter(|e| window.contains(e.accepted_at))
            .collect();
        let one = RowRule::one();
        visitor_groups(&in_window)
            .into_iter()
            .filter(|(_, own)| !self.accepted_rows(own.iter().copied(), &one).is_empty())
            .map(|(visitor, _)| visitor)
            .collect()
    }
}

fn goal_counts(
    goals: &mut BTreeMap<String, Vec<PopulationGoal>>,
    row: String,
    len: usize,
) -> &mut Vec<PopulationGoal> {
    goals
        .entry(row)
        .or_insert_with(|| vec![PopulationGoal::default(); len])
}

/// Browser events with a visitor grouped by visitor (one analytic day, so
/// one group is one visitor-day).
fn visitor_groups<'e>(events: &[&'e RawEvent]) -> BTreeMap<u64, Vec<&'e RawEvent>> {
    let mut out: BTreeMap<u64, Vec<&RawEvent>> = BTreeMap::new();
    for e in events {
        if e.source_class == SourceClass::PublicBrowser
            && let Some(visitor) = e.visitor_id
        {
            out.entry(visitor).or_default().push(e);
        }
    }
    out
}
