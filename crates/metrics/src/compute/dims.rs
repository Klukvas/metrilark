//! Dimension values of events and visits, their caps and ranking.

use super::engagement::is_engagement;
use super::visits::{attribution_event, device_label, first_pageview, last_pageview};
use super::{OTHER_DIM_CAP, OwnedVisit, PATH_CAP, PROP_CAP};
use crate::types::{BillClass, DeviceType, RawEvent, SourceClass};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DimKind {
    Event,
    Visit,
}

pub(super) fn dim_meta(name: &str) -> (DimKind, usize) {
    if name.starts_with("prop:") {
        return (DimKind::Event, PROP_CAP);
    }
    match name {
        "path" => (DimKind::Event, PATH_CAP),
        "name" => (DimKind::Event, OTHER_DIM_CAP),
        "referrer_host" | "referrer_source" | "utm_source" | "utm_medium" | "utm_campaign"
        | "utm_term" | "utm_content" | "entry_path" | "exit_path" | "browser" | "os"
        | "device_type" => (DimKind::Visit, OTHER_DIM_CAP),
        _ => (DimKind::Event, OTHER_DIM_CAP),
    }
}

/// How many values of `dimension` a day keeps by name before the rest fold
/// into `(other)` (ADR-0006 п. 8). A reader that counts one value in
/// ClickHouse instead of F needs it to tell whether F would keep the value.
pub fn dim_cap(dimension: &str) -> usize {
    dim_meta(dimension).1
}

pub(super) fn visit_dim_value(visit: &OwnedVisit<'_>, dim: &str) -> String {
    match dim {
        "referrer_host" | "referrer_source" | "utm_source" | "utm_medium" | "utm_campaign"
        | "utm_term" | "utm_content" => own_visit_dim_value(attribution_event(visit), dim),
        "entry_path" => first_pageview(visit)
            .map(|e| e.path.clone())
            .unwrap_or_default(),
        "exit_path" => last_pageview(visit)
            .map(|e| e.path.clone())
            .unwrap_or_default(),
        _ => own_visit_dim_value(visit.events[0].raw, dim),
    }
}

/// Bots, diagnostic events and engagement signals are outside every event
/// population (metrics.md «Популяции»).
pub fn is_metric_event(e: &RawEvent) -> bool {
    e.device_type != DeviceType::Bot && e.bill_class != BillClass::Diagnostic && !is_engagement(e)
}

/// A metric event F counts in `pageviews`: a browser pageview. Every other
/// metric event is `events` (browser) or `server_events`.
pub fn is_pageview_event(e: &RawEvent) -> bool {
    e.source_class == SourceClass::PublicBrowser && e.name == "pageview"
}

/// A metric event that `sessionize` leaves out of every visit.
pub(super) fn is_outside_visits(e: &RawEvent) -> bool {
    e.source_class != SourceClass::PublicBrowser || e.visitor_id.is_none()
}

/// A visit dimension's value carried by one event: of the visit's
/// attribution or first event inside a visit, the event's own outside any
/// visit (server, browser without visitor). `entry_path` / `exit_path`
/// belong to a visit only — none.
pub fn own_visit_dim_value(e: &RawEvent, dim: &str) -> String {
    match dim {
        "referrer_host" => e.referrer_host.clone(),
        "referrer_source" => e.referrer_source.clone(),
        "utm_source" => e.utm_source.clone(),
        "utm_medium" => e.utm_medium.clone(),
        "utm_campaign" => e.utm_campaign.clone(),
        "utm_term" => e.utm_term.clone(),
        "utm_content" => e.utm_content.clone(),
        "browser" => e.browser.clone(),
        "os" => e.os.clone(),
        "device_type" => device_label(e.device_type).to_string(),
        _ => String::new(),
    }
}

/// An event dimension's value of one event; `None` for a visit dimension.
pub fn event_dim_value(e: &RawEvent, dim: &str) -> Option<String> {
    if let Some(key) = dim.strip_prefix("prop:") {
        return Some(e.properties.get(key).cloned().unwrap_or_default());
    }
    match dim {
        "path" => Some(e.path.clone()),
        "name" => Some(e.name.clone()),
        _ => None,
    }
}

pub(super) fn rank_values(counts: &BTreeMap<String, u64>) -> Vec<String> {
    let mut keys: Vec<&String> = counts.keys().collect();
    keys.sort_by(|a, b| {
        let ca = counts[*a];
        let cb = counts[*b];
        cb.cmp(&ca).then_with(|| {
            let a_null = a.is_empty();
            let b_null = b.is_empty();
            match (a_null, b_null) {
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                _ => a.as_bytes().cmp(b.as_bytes()),
            }
        })
    });
    keys.into_iter().cloned().collect()
}
