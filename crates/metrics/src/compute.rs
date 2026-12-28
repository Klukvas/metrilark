//! Deterministic day aggregate function F (metrics.md + ADR-0006 §6/§8).
//!
//! Pure Rust over already-filtered `events_raw FINAL` rows for one project-day.
//! Query-layer raw path must yield the same numbers (ADR-0006 «Доказательство» §4–5).

mod agg_day;
mod agg_dim;
mod diag;
mod dims;
mod engagement;
mod population;
mod visits;

use crate::cursor::SourceCursor;
use crate::rows::{Agg15mRow, AggDayRow, AggDimRow, DiagDailyRow, VisitRow};
use crate::types::RawEvent;
use agg_day::{build_agg_15m, build_agg_day};
use agg_dim::build_agg_dim;
use chrono::{DateTime, Duration, Utc};
use diag::build_diag;
pub use dims::{dim_cap, event_dim_value, is_metric_event, is_pageview_event, own_visit_dim_value};
use engagement::EngagementIndex;
pub use engagement::{Engagement, MAX_ENGAGED_MS, is_engagement};
pub use population::{
    DayEvent, DayPopulation, GoalMatch, PopulationCell, PopulationFilter, PopulationGoal,
    PopulationRows, PopulationWindow, RowRule, Unfiltered,
};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;
pub use visits::device_label;
use visits::{materialize_visits, sessionize};

const VISIT_GAP: Duration = Duration::minutes(30);
const OTHER: &str = "(other)";
const PROP_CAP: usize = 1_000;
const PATH_CAP: usize = 50_000;
const OTHER_DIM_CAP: usize = 10_000;
const PROP_SKIP_CARDINALITY: usize = 100_000;
const REMOVED_KEY_CAP: usize = 50;

/// Fully computed day tables for one (project, environment, day). Marker-ready.
#[derive(Debug, Clone, PartialEq)]
pub struct DayBuild {
    pub visits: Vec<VisitRow>,
    pub agg_15m: Vec<Agg15mRow>,
    pub agg_dim: Vec<AggDimRow>,
    pub diag: Vec<DiagDailyRow>,
    /// `None` when the day has no metric population (ADR-0006 §6: no marker).
    pub agg_day: Option<AggDayRow>,
}

#[derive(Debug, Clone)]
struct IndexedEvent<'a> {
    raw: &'a RawEvent,
    t_eff: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct OwnedVisit<'a> {
    events: Vec<IndexedEvent<'a>>,
}

#[derive(Debug, Clone, Copy)]
struct Scope {
    organization_id: Uuid,
    project_id: Uuid,
    environment_id: Uuid,
    generation: u64,
    analytic_date: chrono::NaiveDate,
}

impl Scope {
    fn from_event(e: &RawEvent) -> Self {
        Self {
            organization_id: e.organization_id,
            project_id: e.project_id,
            environment_id: e.environment_id,
            generation: e.generation,
            analytic_date: e.analytic_date,
        }
    }
}

/// Build F for one project-day. `events` must already apply the deletion registry
/// (dropped org/generation, stripped keys) and come from `events_raw FINAL`.
pub fn build_day(events: &[RawEvent], source: SourceCursor, built_at: DateTime<Utc>) -> DayBuild {
    build_day_inner(events, source, built_at, None)
}

/// Like [`build_day`], but fold selected dimensions with a forced top-K set.
///
/// Used for partial `until` / "today" cuts: identity (v′, daily tail) comes from
/// the full unfiltered day; metrics re-run F on the cut stream with that kept set
/// (metrics.md / ADR-0006 §8).
pub fn build_day_with_dim_kept(
    events: &[RawEvent],
    source: SourceCursor,
    built_at: DateTime<Utc>,
    kept_by_dim: &BTreeMap<String, BTreeSet<String>>,
) -> DayBuild {
    build_day_inner(events, source, built_at, Some(kept_by_dim))
}

/// Named dimension values from a full-day `agg_dim` (excludes `(other)`).
pub fn named_dim_values(agg_dim: &[AggDimRow], dimension: &str) -> BTreeSet<String> {
    agg_dim
        .iter()
        .filter(|r| r.dimension == dimension && r.value != OTHER)
        .map(|r| r.value.clone())
        .collect()
}

/// Whether full-day `agg_dim` stored a non-empty `(other)` for `dimension`.
pub fn dim_has_other(agg_dim: &[AggDimRow], dimension: &str) -> bool {
    agg_dim
        .iter()
        .any(|r| r.dimension == dimension && r.value == OTHER && (r.events + r.pageviews) > 0)
}

fn build_day_inner(
    events: &[RawEvent],
    source: SourceCursor,
    built_at: DateTime<Utc>,
    kept_by_dim: Option<&BTreeMap<String, BTreeSet<String>>>,
) -> DayBuild {
    let diag = build_diag(events);
    let metric_events: Vec<&RawEvent> = events.iter().filter(|e| is_metric_event(e)).collect();

    if metric_events.is_empty() {
        return DayBuild {
            visits: Vec::new(),
            agg_15m: Vec::new(),
            agg_dim: Vec::new(),
            diag,
            agg_day: None,
        };
    }

    let scope = Scope::from_event(metric_events[0]);
    let visits = sessionize(&metric_events);
    let visit_rows = materialize_visits(&scope, &visits);
    let agg_15m = build_agg_15m(&scope, &metric_events, &visits);
    let agg_dim = build_agg_dim(
        &scope,
        &metric_events,
        &visits,
        &EngagementIndex::new(events),
        kept_by_dim,
    );
    let agg_day = Some(build_agg_day(
        &scope,
        &metric_events,
        &visits,
        source,
        built_at,
    ));

    DayBuild {
        visits: visit_rows,
        agg_15m,
        agg_dim,
        diag,
        agg_day,
    }
}

/// Strip deleted property keys from a raw row (ADR-0006 §6 step 3).
pub fn strip_deleted_keys(mut row: RawEvent, deleted: &BTreeSet<&str>) -> RawEvent {
    if deleted.is_empty() {
        return row;
    }
    row.properties.retain(|k, _| !deleted.contains(k.as_str()));
    row.redacted_keys
        .retain(|k, _| !deleted.contains(k.as_str()));
    row.removed_keys.retain(|k| !deleted.contains(k.as_str()));
    row
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod population_tests;
