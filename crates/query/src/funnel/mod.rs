//! Funnel report assembly (metrics.md «Воронка», ADR-0006 §7 — raw, no `windowFunnel`).
//!
//! Sequential visitor-day levels: restart from every step-1 event; one event closes
//! at most one step in a chain; windows `visit` / `1h` / `6h` / `day`. Visit
//! sessionization mirrors `metrilark-metrics` (30‑minute gap on `t_eff`).

mod level;

use crate::overview::NullReason;
use crate::values::round_ratio;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_control::goal::{FunnelWindow, StepKind, StepMatch};
use metrilark_metrics::{BillClass, DeviceType, FunnelEvent, SourceClass};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const LOW_SAMPLE: i128 = 30;

/// Counts of visitor-days that reached each step (level ≥ k).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunnelCounts {
    /// `visitors[k-1]` = visitor-days with level ≥ k.
    pub visitors: Vec<u64>,
}

impl FunnelCounts {
    pub fn zeros(n_steps: usize) -> Self {
        Self {
            visitors: vec![0; n_steps],
        }
    }

    /// Step-wise sum. Exact across analytic days: a visitor-day never spans two.
    pub fn plus(&self, other: &FunnelCounts) -> FunnelCounts {
        let len = self.visitors.len().max(other.visitors.len());
        let at = |counts: &FunnelCounts, i: usize| counts.visitors.get(i).copied().unwrap_or(0);
        FunnelCounts {
            visitors: (0..len)
                .map(|i| at(self, i).saturating_add(at(other, i)))
                .collect(),
        }
    }
}

/// Compute per-step visitor-day counts from raw browser events (one or more days).
///
/// Events must already apply any `accepted_at` cut. Only `public_browser` rows
/// with a visitor contribute; bots and diagnostic rows are skipped.
pub fn compute_funnel_counts(
    events: &[FunnelEvent],
    steps: &[StepMatch],
    window: FunnelWindow,
) -> FunnelCounts {
    let n = steps.len();
    if n < 2 {
        return FunnelCounts::zeros(n);
    }
    let mut by_visitor_day: BTreeMap<(u64, NaiveDate), Vec<&FunnelEvent>> = BTreeMap::new();
    for event in events.iter().filter(|e| counts_for_funnel(e)) {
        if let Some(visitor) = event.visitor_id {
            by_visitor_day
                .entry((visitor, event.analytic_date))
                .or_default()
                .push(event);
        }
    }

    let mut counts = FunnelCounts::zeros(n);
    for mut group in by_visitor_day.into_values() {
        group.sort_by(|a, b| order_key(a).cmp(&order_key(b)));
        let sessionized = level::sessionize(&group);
        let reached = level::max_level(&sessionized, steps, window);
        for visitors in counts.visitors.iter_mut().take(reached) {
            *visitors = visitors.saturating_add(1);
        }
    }
    counts
}

fn counts_for_funnel(event: &FunnelEvent) -> bool {
    event.device_type != DeviceType::Bot
        && event.bill_class != BillClass::Diagnostic
        && event.source_class == SourceClass::PublicBrowser
}

fn order_key(e: &FunnelEvent) -> (DateTime<Utc>, u16, &[u8]) {
    (e.accepted_at, e.batch_index, e.event_id.as_bytes())
}

/// Assemble OpenAPI `FunnelResult`.
pub fn assemble_funnel(
    window: FunnelWindow,
    steps: &[StepMatch],
    counts: Option<&FunnelCounts>,
    matches_project_timezone: bool,
    unavailable: bool,
) -> Value {
    // Priority: data_unavailable → timezone_differs_from_project → no_denominator.
    if unavailable {
        return json!({
            "window": window.as_str(),
            "unit": "visitor_days",
            "estimate": true,
            "steps": Value::Null,
            "conversion_rate": Value::Null,
            "reason": NullReason::DataUnavailable.as_str(),
        });
    }
    if !matches_project_timezone {
        return json!({
            "window": window.as_str(),
            "unit": "visitor_days",
            "estimate": true,
            "steps": Value::Null,
            "conversion_rate": Value::Null,
            "reason": NullReason::TimezoneDiffers.as_str(),
        });
    }

    let n = steps.len();
    let visitors = counts
        .map(|c| c.visitors.clone())
        .unwrap_or_else(|| vec![0; n]);
    let mut step_rows = Vec::with_capacity(n);
    for (i, step) in steps.iter().enumerate() {
        let v = visitors.get(i).copied().unwrap_or(0);
        let mut row = json!({
            "index": i + 1,
            "match": step_match_json(step),
            "visitors": v,
        });
        if i > 0 {
            let prev = visitors.get(i - 1).copied().unwrap_or(0);
            row["dropoff"] = json!(prev.saturating_sub(v));
        }
        step_rows.push(row);
    }

    let denom = visitors.first().copied().unwrap_or(0) as i128;
    let numer = visitors.last().copied().unwrap_or(0) as i128;
    if denom == 0 {
        return json!({
            "window": window.as_str(),
            "unit": "visitor_days",
            "estimate": true,
            "steps": step_rows,
            "conversion_rate": Value::Null,
            "numerator": 0,
            "denominator": 0,
            "low_sample": true,
            "reason": NullReason::NoDenominator.as_str(),
        });
    }

    let rate = round_ratio(numer, denom, 4)
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    // OpenAPI examples use bare `1` for exact 1.0; keep f64 and let serde emit 1.0 —
    // fixture compare normalizes. Prefer integer-looking 1 when exact.
    let rate_json = if numer == denom {
        json!(1)
    } else {
        json!(rate)
    };

    json!({
        "window": window.as_str(),
        "unit": "visitor_days",
        "estimate": true,
        "steps": step_rows,
        "conversion_rate": rate_json,
        "numerator": numer,
        "denominator": denom,
        "low_sample": denom < LOW_SAMPLE,
    })
}

fn step_match_json(step: &StepMatch) -> Value {
    match step.kind {
        StepKind::Pageview => json!({
            "type": "pageview",
            "path": step.path.as_deref().unwrap_or(""),
        }),
        StepKind::Event => {
            let mut m = json!({
                "type": "event",
                "name": step.name.as_deref().unwrap_or(""),
            });
            if let Some(class) = &step.source_class {
                m["source_class"] = json!(class.as_str());
            }
            m
        }
    }
}

/// Parse stored funnel definition steps JSON into `StepMatch` list.
pub fn parse_funnel_steps(value: &Value) -> Option<Vec<StepMatch>> {
    let arr = value.as_array()?;
    arr.iter()
        .map(|item| {
            let kind = item.get("type")?.as_str()?;
            match kind {
                "pageview" => Some(StepMatch {
                    kind: StepKind::Pageview,
                    path: item.get("path")?.as_str().map(str::to_owned),
                    name: None,
                    source_class: None,
                }),
                "event" => Some(StepMatch {
                    kind: StepKind::Event,
                    path: None,
                    name: item.get("name")?.as_str().map(str::to_owned),
                    source_class: item
                        .get("source_class")
                        .and_then(Value::as_str)
                        .and_then(metrilark_control::goal::SourceClass::parse),
                }),
                _ => None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
