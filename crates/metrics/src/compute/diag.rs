//! Diagnostic day rows (`diag_daily`).

use super::dims::rank_values;
use super::engagement::is_engagement;
use super::{OTHER, REMOVED_KEY_CAP, Scope};
use crate::rows::DiagDailyRow;
use crate::types::{BillClass, DeviceType, RawEvent, SourceClass};
use std::collections::BTreeMap;

pub(super) fn build_diag(events: &[RawEvent]) -> Vec<DiagDailyRow> {
    if events.is_empty() {
        return Vec::new();
    }
    let scope = Scope::from_event(&events[0]);
    let mut bots = 0u64;
    let mut no_visitor = 0u64;
    let mut rules: BTreeMap<String, u64> = BTreeMap::new();
    let mut redacted: BTreeMap<String, u64> = BTreeMap::new();
    let mut removed: BTreeMap<String, u64> = BTreeMap::new();

    for e in events {
        // A signal reports on a pageview the same bot already sent: it is
        // not one more bot event.
        if is_engagement(e) {
            continue;
        }
        if e.device_type == DeviceType::Bot {
            bots += 1;
        }
        if e.source_class == SourceClass::PublicBrowser
            && e.visitor_id.is_none()
            && e.device_type != DeviceType::Bot
            && e.bill_class != BillClass::Diagnostic
        {
            no_visitor += 1;
        }
        for k in e.redacted_rules.keys() {
            *rules.entry(k.clone()).or_default() += 1;
        }
        for k in e.redacted_keys.keys() {
            *redacted.entry(k.clone()).or_default() += 1;
        }
        for k in &e.removed_keys {
            *removed.entry(k.clone()).or_default() += 1;
        }
    }

    let mut rows = Vec::new();
    let mut push = |kind: &str, key: &str, value: u64| {
        if value == 0 {
            return;
        }
        rows.push(DiagDailyRow {
            organization_id: scope.organization_id,
            project_id: scope.project_id,
            environment_id: scope.environment_id,
            generation: scope.generation,
            analytic_date: scope.analytic_date,
            kind: kind.to_string(),
            key: key.to_string(),
            value,
        });
    };
    push("bot_events", "", bots);
    push("no_visitor_events", "", no_visitor);
    for (k, v) in &rules {
        push("redaction_rule", k, *v);
    }
    for (k, v) in &redacted {
        push("redacted_key", k, *v);
    }
    let ranked = rank_values(&removed);
    let mut other = 0u64;
    for (i, k) in ranked.iter().enumerate() {
        let v = removed[k];
        if i < REMOVED_KEY_CAP {
            push("removed_key", k, v);
        } else {
            other += v;
        }
    }
    push("removed_key", OTHER, other);
    rows
}
