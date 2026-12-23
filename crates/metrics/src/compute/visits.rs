//! Visits of one day: sessionization and the materialized visit rows.

use super::{IndexedEvent, OwnedVisit, Scope, VISIT_GAP};
use crate::cursor::CURRENT_METRICS_V;
use crate::rows::VisitRow;
use crate::types::{DeviceType, RawEvent, SourceClass};
use chrono::{DateTime, Utc};
use std::collections::{BTreeMap, BTreeSet, HashMap};

fn order_key(e: &RawEvent) -> (DateTime<Utc>, u16, &[u8]) {
    (e.accepted_at, e.batch_index, e.event_id.as_bytes())
}

pub(super) fn sessionize<'a>(events: &[&'a RawEvent]) -> Vec<OwnedVisit<'a>> {
    let mut by_visitor: BTreeMap<u64, Vec<&'a RawEvent>> = BTreeMap::new();
    for e in events {
        if e.source_class == SourceClass::PublicBrowser
            && let Some(vid) = e.visitor_id
        {
            by_visitor.entry(vid).or_default().push(*e);
        }
    }

    let mut visits = Vec::new();
    for (_vid, mut group) in by_visitor {
        group.sort_by(|a, b| order_key(a).cmp(&order_key(b)));
        let mut indexed = Vec::with_capacity(group.len());
        let mut running = DateTime::<Utc>::MIN_UTC;
        for (i, raw) in group.into_iter().enumerate() {
            let t_eff = if i == 0 {
                raw.t_raw
            } else {
                running.max(raw.t_raw)
            };
            running = t_eff;
            indexed.push(IndexedEvent { raw, t_eff });
        }
        let mut current: Vec<IndexedEvent<'a>> = Vec::new();
        for ev in indexed {
            if let Some(prev) = current.last() {
                let gap = ev.t_eff - prev.t_eff;
                if gap > VISIT_GAP {
                    visits.push(OwnedVisit {
                        events: std::mem::take(&mut current),
                    });
                }
            }
            current.push(ev);
        }
        if !current.is_empty() {
            visits.push(OwnedVisit { events: current });
        }
    }
    visits
}

pub(super) fn attribution_event<'a>(visit: &'a OwnedVisit<'a>) -> &'a RawEvent {
    visit
        .events
        .iter()
        .find(|e| e.raw.name == "pageview")
        .map(|e| e.raw)
        .unwrap_or(visit.events[0].raw)
}

pub(super) fn first_pageview<'a>(visit: &'a OwnedVisit<'a>) -> Option<&'a RawEvent> {
    visit
        .events
        .iter()
        .find(|e| e.raw.name == "pageview")
        .map(|e| e.raw)
}

pub(super) fn last_pageview<'a>(visit: &'a OwnedVisit<'a>) -> Option<&'a RawEvent> {
    visit
        .events
        .iter()
        .rev()
        .find(|e| e.raw.name == "pageview")
        .map(|e| e.raw)
}

pub(super) fn is_bounce(visit: &OwnedVisit<'_>) -> bool {
    visit.events.len() == 1 && visit.events[0].raw.name == "pageview"
}

pub(super) fn duration_us(visit: &OwnedVisit<'_>) -> u64 {
    let first = visit.events[0].t_eff;
    let last = visit.events[visit.events.len() - 1].t_eff;
    (last - first).num_microseconds().unwrap_or(0).max(0) as u64
}

pub(super) fn pageviews_in(visit: &OwnedVisit<'_>) -> u32 {
    visit
        .events
        .iter()
        .filter(|e| e.raw.name == "pageview")
        .count() as u32
}

/// `device_type` as stored and reported.
pub fn device_label(d: DeviceType) -> &'static str {
    match d {
        DeviceType::Unknown => "unknown",
        DeviceType::Desktop => "desktop",
        DeviceType::Mobile => "mobile",
        DeviceType::Tablet => "tablet",
        DeviceType::Bot => "bot",
    }
}

pub(super) fn materialize_visits(scope: &Scope, visits: &[OwnedVisit<'_>]) -> Vec<VisitRow> {
    let mut rows = Vec::with_capacity(visits.len());
    let mut visit_no_by_visitor: HashMap<u64, u16> = HashMap::new();
    let mut ordered: Vec<&OwnedVisit<'_>> = visits.iter().collect();
    ordered.sort_by(|a, b| {
        let va = a.events[0].raw.visitor_id.unwrap_or(0);
        let vb = b.events[0].raw.visitor_id.unwrap_or(0);
        va.cmp(&vb)
            .then_with(|| a.events[0].t_eff.cmp(&b.events[0].t_eff))
            .then_with(|| order_key(a.events[0].raw).cmp(&order_key(b.events[0].raw)))
    });

    for visit in ordered {
        let first = visit.events[0].raw;
        let Some(vid) = first.visitor_id else {
            continue;
        };
        let visit_no = {
            let n = visit_no_by_visitor.entry(vid).or_insert(0);
            *n = n.saturating_add(1);
            *n
        };
        let src = attribution_event(visit);
        let entry = first_pageview(visit)
            .map(|e| e.path.clone())
            .unwrap_or_default();
        let exit = last_pageview(visit)
            .map(|e| e.path.clone())
            .unwrap_or_default();
        let mut paths: BTreeSet<String> = BTreeSet::new();
        let mut names: BTreeSet<String> = BTreeSet::new();
        for e in &visit.events {
            if !e.raw.path.is_empty() {
                paths.insert(e.raw.path.clone());
            }
            names.insert(e.raw.name.clone());
        }
        rows.push(VisitRow {
            organization_id: scope.organization_id,
            project_id: scope.project_id,
            environment_id: scope.environment_id,
            generation: scope.generation,
            analytic_date: scope.analytic_date,
            metrics_v: CURRENT_METRICS_V,
            visitor_id: vid,
            visit_no,
            t_first: visit.events[0].t_eff,
            t_last: visit.events[visit.events.len() - 1].t_eff,
            events: visit.events.len() as u32,
            pageviews: pageviews_in(visit),
            is_bounce: is_bounce(visit),
            duration_us: duration_us(visit),
            entry_path: entry,
            exit_path: exit,
            referrer_host: src.referrer_host.clone(),
            referrer_source: src.referrer_source.clone(),
            utm_source: src.utm_source.clone(),
            utm_medium: src.utm_medium.clone(),
            utm_campaign: src.utm_campaign.clone(),
            utm_term: src.utm_term.clone(),
            utm_content: src.utm_content.clone(),
            r#ref: src.r#ref.clone(),
            // First event of the visit (report Q1 if first-pageview is required).
            browser: first.browser.clone(),
            os: first.os.clone(),
            device_type: first.device_type,
            paths: paths.into_iter().collect(),
            event_names: names.into_iter().collect(),
        });
    }
    rows
}
