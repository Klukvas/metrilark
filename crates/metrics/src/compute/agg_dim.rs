//! Per-dimension day rows (`agg_dim`): counters by value with the
//! `(other)` fold.

use super::dims::{
    DimKind, dim_meta, event_dim_value, is_outside_visits, is_pageview_event, own_visit_dim_value,
    rank_values, visit_dim_value,
};
use super::engagement::{Engagement, EngagementIndex};
use super::visits::{duration_us, is_bounce, pageviews_in};
use super::{OTHER, OwnedVisit, PROP_SKIP_CARDINALITY, Scope};
use crate::cursor::CURRENT_METRICS_V;
use crate::rows::AggDimRow;
use crate::types::{RawEvent, SourceClass};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Default)]
struct DimAcc {
    events: u64,
    pageviews: u64,
    visit_ids: HashSet<usize>,
    visitor_ids: HashSet<u64>,
    /// Visitors with a pageview in the cell: a pageview goal's conversion
    /// (metrics.md «Цели и конверсия»), not any event on the path.
    pageview_visitor_ids: HashSet<u64>,
    visit_pageviews: u64,
    bounces: u64,
    duration_us: u64,
    engagement: Engagement,
}

impl DimAcc {
    fn count_event(&mut self, e: &RawEvent, engagement: &EngagementIndex<'_>) {
        if is_pageview_event(e) {
            self.pageviews += 1;
            self.engagement.count(engagement.of(e));
        } else {
            self.events += 1;
        }
    }
}

/// Every metric event of the day counted under its value of `dim` — the
/// ranking key of the daily top-K (ADR-0006 п. 8): an event's own value for
/// an event dimension; for a visit dimension the visit's value, an event
/// outside any visit its own.
pub(super) fn value_counts(
    events: &[&RawEvent],
    visits: &[OwnedVisit<'_>],
    dim: &str,
    kind: DimKind,
) -> BTreeMap<String, u64> {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    match kind {
        DimKind::Event => {
            for e in events {
                if let Some(v) = event_dim_value(e, dim) {
                    *counts.entry(v).or_default() += 1;
                }
            }
        }
        DimKind::Visit => {
            for visit in visits {
                let v = visit_dim_value(visit, dim);
                *counts.entry(v).or_default() += visit.events.len() as u64;
            }
            for e in events.iter().filter(|e| is_outside_visits(e)) {
                *counts.entry(own_visit_dim_value(e, dim)).or_default() += 1;
            }
        }
    }
    counts
}

/// A property key with more than [`PROP_SKIP_CARDINALITY`] values in the
/// day is not aggregated (ADR-0006 п. 8).
pub(super) fn prop_cardinality_skipped(events: &[&RawEvent], dim: &str) -> bool {
    if !dim.starts_with("prop:") {
        return false;
    }
    let distinct: BTreeSet<String> = events
        .iter()
        .filter_map(|e| event_dim_value(e, dim))
        .collect();
    distinct.len() > PROP_SKIP_CARDINALITY
}

/// The daily top-`cap` of `counts` by the breakdown comparator.
pub(super) fn ranked_kept(counts: &BTreeMap<String, u64>, cap: usize) -> HashSet<String> {
    rank_values(counts).into_iter().take(cap).collect()
}

pub(super) fn build_agg_dim(
    scope: &Scope,
    events: &[&RawEvent],
    visits: &[OwnedVisit<'_>],
    engagement: &EngagementIndex<'_>,
    kept_by_dim: Option<&BTreeMap<String, BTreeSet<String>>>,
) -> Vec<AggDimRow> {
    let mut dimensions: Vec<String> = vec![
        "path".into(),
        "name".into(),
        "referrer_host".into(),
        "referrer_source".into(),
        "utm_source".into(),
        "utm_medium".into(),
        "utm_campaign".into(),
        "utm_term".into(),
        "utm_content".into(),
        "entry_path".into(),
        "exit_path".into(),
        "browser".into(),
        "os".into(),
        "device_type".into(),
    ];
    let mut prop_keys: BTreeSet<&str> = BTreeSet::new();
    for e in events {
        for k in e.properties.keys() {
            prop_keys.insert(k.as_str());
        }
    }
    for k in prop_keys {
        dimensions.push(format!("prop:{k}"));
    }

    let mut out = Vec::new();
    for dim in dimensions {
        let (kind, cap) = dim_meta(&dim);
        if prop_cardinality_skipped(events, &dim) {
            continue;
        }

        let kept: HashSet<String> = if let Some(forced) = kept_by_dim.and_then(|m| m.get(&dim)) {
            forced.iter().cloned().collect()
        } else {
            ranked_kept(&value_counts(events, visits, &dim, kind), cap)
        };
        let fold = |v: &str| -> String {
            if kept.contains(v) {
                v.to_string()
            } else {
                OTHER.to_string()
            }
        };

        let mut cells: BTreeMap<(i8, String), DimAcc> = BTreeMap::new();

        match kind {
            DimKind::Event => {
                for e in events {
                    let Some(raw_v) = event_dim_value(e, &dim) else {
                        continue;
                    };
                    let value = fold(&raw_v);
                    let key = (e.source_class as i8, value);
                    cells.entry(key).or_default().count_event(e, engagement);
                }
                for (i, visit) in visits.iter().enumerate() {
                    // Value → whether one of the visit's pageviews carries it.
                    let mut values_in_visit: HashMap<String, bool> = HashMap::new();
                    for e in &visit.events {
                        if let Some(raw_v) = event_dim_value(e.raw, &dim) {
                            *values_in_visit.entry(fold(&raw_v)).or_default() |=
                                is_pageview_event(e.raw);
                        }
                    }
                    for (value, has_pageview) in values_in_visit {
                        let key = (SourceClass::PublicBrowser as i8, value);
                        let cell = cells.entry(key).or_default();
                        if cell.visit_ids.insert(i) {
                            cell.visit_pageviews += u64::from(pageviews_in(visit));
                            if is_bounce(visit) {
                                cell.bounces += 1;
                            }
                            cell.duration_us += duration_us(visit);
                            if let Some(vid) = visit.events[0].raw.visitor_id {
                                cell.visitor_ids.insert(vid);
                                if has_pageview {
                                    cell.pageview_visitor_ids.insert(vid);
                                }
                            }
                        }
                    }
                }
            }
            DimKind::Visit => {
                for (i, visit) in visits.iter().enumerate() {
                    let value = fold(&visit_dim_value(visit, &dim));
                    let key = (SourceClass::PublicBrowser as i8, value);
                    let cell = cells.entry(key).or_default();
                    for e in &visit.events {
                        cell.count_event(e.raw, engagement);
                    }
                    cell.visit_ids.insert(i);
                    if let Some(vid) = visit.events[0].raw.visitor_id {
                        cell.visitor_ids.insert(vid);
                        if pageviews_in(visit) > 0 {
                            cell.pageview_visitor_ids.insert(vid);
                        }
                    }
                    cell.visit_pageviews += u64::from(pageviews_in(visit));
                    if is_bounce(visit) {
                        cell.bounces += 1;
                    }
                    cell.duration_us += duration_us(visit);
                }
                // An event outside any visit (server, browser without
                // visitor) carries its own value (metrics.md «Realtime»,
                // `sources`): rows + `other` sum to `overview` counters.
                for e in events.iter().filter(|e| is_outside_visits(e)) {
                    let value = fold(&own_visit_dim_value(e, &dim));
                    cells
                        .entry((e.source_class as i8, value))
                        .or_default()
                        .count_event(e, engagement);
                }
            }
        }

        for ((sc, value), acc) in cells {
            let source_class =
                SourceClass::from_code(i16::from(sc)).unwrap_or(SourceClass::PublicBrowser);
            out.push(AggDimRow {
                organization_id: scope.organization_id,
                project_id: scope.project_id,
                environment_id: scope.environment_id,
                generation: scope.generation,
                analytic_date: scope.analytic_date,
                metrics_v: CURRENT_METRICS_V,
                dimension: dim.clone(),
                source_class,
                value,
                events: acc.events,
                pageviews: acc.pageviews,
                visits: acc.visit_ids.len() as u64,
                visit_pageviews: acc.visit_pageviews,
                bounces: acc.bounces,
                duration_us: acc.duration_us,
                visitor_days: acc.visitor_ids.len() as u64,
                pageview_visitor_days: acc.pageview_visitor_ids.len() as u64,
                engaged_ms: acc.engagement.ms,
                engaged_pageviews: acc.engagement.pageviews,
            });
        }
    }
    out.sort_by(|a, b| {
        (&a.dimension, a.source_class as i8, a.value.as_str()).cmp(&(
            &b.dimension,
            b.source_class as i8,
            b.value.as_str(),
        ))
    });
    out
}
