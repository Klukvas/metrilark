//! Goals report assembly (metrics.md «Цели и конверсия», OpenAPI GoalsResult).
//!
//! Browser goals: `conversion_rate` = converted visitor-days / overview visitors (F).
//! Server goals (`trusted_server`): only `goal_events`; conversion null `no_visitor_identity`.
//! Pageview goals match canonical path exactly (case-sensitive).

use crate::compare::{CompareMode, relative_change};
use crate::overview::{ChangeReason, NullReason};
use crate::values::{round_change, round_ratio};
use serde_json::{Value, json};

const LOW_SAMPLE: i128 = 30;

/// One side of a goal's period totals (current or previous).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GoalSide {
    /// Matching events (pageviews for pageview goals, events otherwise).
    pub goal_events: u64,
    /// Visitor-days with ≥1 matching browser event (conversion numerator).
    pub converted_visitor_days: u64,
    pub unavailable: bool,
}

/// Shared denominator side (overview visitors from the same F / fold).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VisitorsSide {
    pub visitors: u64,
    pub unavailable: bool,
}

/// Assemble one GoalsResult row (`goal_id`, `name`, `source_class`, `metrics`).
#[allow(clippy::too_many_arguments)]
pub fn assemble_goal_row(
    goal_id: &str,
    name: &str,
    source_class: &str,
    trusted_server: bool,
    current: GoalSide,
    previous: Option<GoalSide>,
    visitors: VisitorsSide,
    previous_visitors: Option<VisitorsSide>,
    compare: CompareMode,
    incomplete_baseline: bool,
    matches_project_timezone: bool,
) -> Value {
    // goal_events count in any timezone; in a foreign one the cells are
    // already grouped by the report's dates (`report_tz_goals`).
    let events = metric_goal_events(current, previous, compare, incomplete_baseline);
    let conversion = metric_conversion(
        trusted_server,
        current,
        previous,
        visitors,
        previous_visitors,
        compare,
        incomplete_baseline,
        matches_project_timezone,
    );
    json!({
        "goal_id": goal_id,
        "name": name,
        "source_class": source_class,
        "metrics": [events, conversion],
    })
}

pub(crate) fn metric_goal_events(
    current: GoalSide,
    previous: Option<GoalSide>,
    compare: CompareMode,
    incomplete_baseline: bool,
) -> Value {
    let cur = events_value(current);
    let mut out = counter_metric("goal_events", &cur);
    if compare == CompareMode::None {
        return out;
    }
    out["change_kind"] = json!("relative");
    if incomplete_baseline {
        out["previous"] = Value::Null;
        out["change"] = Value::Null;
        out["change_reason"] = json!(ChangeReason::IncompleteBaseline.as_str());
        return out;
    }
    let prev = events_value(previous.unwrap_or_default());
    attach_counter_previous(&mut out, &cur, &prev);
    out
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn metric_conversion(
    trusted_server: bool,
    current: GoalSide,
    previous: Option<GoalSide>,
    visitors: VisitorsSide,
    previous_visitors: Option<VisitorsSide>,
    compare: CompareMode,
    incomplete_baseline: bool,
    matches_project_timezone: bool,
) -> Value {
    let cur = conversion_value(trusted_server, current, visitors, matches_project_timezone);
    let mut out = fraction_metric("conversion_rate", &cur);
    if compare == CompareMode::None {
        return out;
    }
    out["change_kind"] = json!("absolute");
    if incomplete_baseline {
        out["previous"] = Value::Null;
        out["change"] = Value::Null;
        out["change_reason"] = json!(ChangeReason::IncompleteBaseline.as_str());
        return out;
    }
    let prev = conversion_value(
        trusted_server,
        previous.unwrap_or_default(),
        previous_visitors.unwrap_or_default(),
        matches_project_timezone,
    );
    attach_fraction_previous(&mut out, &cur, &prev);
    out
}

/// `conversion_rate` of the `(other)` row of an event dimension: visitor-day
/// levels are not available there (OpenAPI `BreakdownResult.other`), unless
/// the side lies wholly in a gap.
pub(crate) fn metric_conversion_not_available_for_other(
    unavailable: bool,
    compare: CompareMode,
    incomplete_baseline: bool,
) -> Value {
    let reason = if unavailable {
        NullReason::DataUnavailable
    } else {
        NullReason::NotAvailableForOther
    };
    let null = MetricValue {
        value: None,
        reason: Some(reason),
        numerator: None,
        denominator: None,
        int_value: None,
    };
    let mut out = fraction_metric("conversion_rate", &null);
    if compare == CompareMode::None {
        return out;
    }
    out["change_kind"] = json!("absolute");
    if incomplete_baseline {
        out["previous"] = Value::Null;
        out["change"] = Value::Null;
        out["change_reason"] = json!(ChangeReason::IncompleteBaseline.as_str());
        return out;
    }
    let previous = MetricValue {
        reason: Some(NullReason::NotAvailableForOther),
        ..null.clone()
    };
    attach_fraction_previous(&mut out, &null, &previous);
    out
}

#[derive(Debug, Clone)]
struct MetricValue {
    value: Option<String>,
    reason: Option<NullReason>,
    numerator: Option<i128>,
    denominator: Option<i128>,
    int_value: Option<i128>,
}

fn events_value(side: GoalSide) -> MetricValue {
    if side.unavailable {
        return MetricValue {
            value: None,
            reason: Some(NullReason::DataUnavailable),
            numerator: None,
            denominator: None,
            int_value: None,
        };
    }
    MetricValue {
        value: Some(side.goal_events.to_string()),
        reason: None,
        numerator: None,
        denominator: None,
        int_value: Some(side.goal_events as i128),
    }
}

fn conversion_value(
    trusted_server: bool,
    side: GoalSide,
    visitors: VisitorsSide,
    matches_project_timezone: bool,
) -> MetricValue {
    // Priority: data_unavailable → no_visitor_identity → timezone → no_denominator
    if side.unavailable || visitors.unavailable {
        return MetricValue {
            value: None,
            reason: Some(NullReason::DataUnavailable),
            numerator: None,
            denominator: None,
            int_value: None,
        };
    }
    if trusted_server {
        return MetricValue {
            value: None,
            reason: Some(NullReason::NoVisitorIdentity),
            numerator: None,
            denominator: None,
            int_value: None,
        };
    }
    if !matches_project_timezone {
        return MetricValue {
            value: None,
            reason: Some(NullReason::TimezoneDiffers),
            numerator: None,
            denominator: None,
            int_value: None,
        };
    }
    let num = side.converted_visitor_days as i128;
    let den = visitors.visitors as i128;
    if den == 0 {
        return MetricValue {
            value: None,
            reason: Some(NullReason::NoDenominator),
            numerator: Some(num),
            denominator: Some(0),
            int_value: None,
        };
    }
    MetricValue {
        value: round_ratio(num, den, 4),
        reason: None,
        numerator: Some(num),
        denominator: Some(den),
        int_value: None,
    }
}

fn counter_metric(key: &str, cur: &MetricValue) -> Value {
    let mut out = json!({
        "key": key,
        "unit": "count",
        "estimate": false,
        "suppressed": false,
    });
    fill_value(&mut out, cur);
    out
}

fn fraction_metric(key: &str, cur: &MetricValue) -> Value {
    let mut out = json!({
        "key": key,
        "unit": "fraction",
        "estimate": true,
        "suppressed": false,
    });
    fill_value(&mut out, cur);
    if let (Some(n), Some(d)) = (cur.numerator, cur.denominator) {
        match cur.reason {
            None | Some(NullReason::NoDenominator) => {
                out["numerator"] = json!(n);
                out["denominator"] = json!(d);
                out["low_sample"] = json!(d < LOW_SAMPLE);
            }
            _ => {}
        }
    }
    out
}

fn fill_value(out: &mut Value, cur: &MetricValue) {
    match (&cur.value, cur.reason) {
        (Some(v), None) => {
            if let Some(i) = cur.int_value {
                out["value"] = json!(i);
            } else if let Ok(f) = v.parse::<f64>() {
                out["value"] = json!(f);
            } else {
                out["value"] = json!(v);
            }
        }
        (_, Some(reason)) => {
            out["value"] = Value::Null;
            out["reason"] = json!(reason.as_str());
        }
        _ => {
            out["value"] = Value::Null;
            out["reason"] = json!(NullReason::NoDenominator.as_str());
        }
    }
}

fn attach_counter_previous(out: &mut Value, cur: &MetricValue, prev: &MetricValue) {
    match (&prev.value, prev.reason) {
        (Some(_), None) => {
            if let Some(i) = prev.int_value {
                out["previous"] = json!(i);
            }
        }
        (_, Some(reason)) => {
            out["previous"] = Value::Null;
            out["previous_reason"] = json!(reason.as_str());
        }
        _ => {
            out["previous"] = Value::Null;
            out["previous_reason"] = json!(NullReason::DataUnavailable.as_str());
        }
    }
    if cur.value.is_none() {
        out["change"] = Value::Null;
        out["change_reason"] = json!(ChangeReason::NoValue.as_str());
        return;
    }
    if prev.value.is_none() {
        out["change"] = Value::Null;
        out["change_reason"] = json!(ChangeReason::NoBaseline.as_str());
        return;
    }
    let cur_i = cur.int_value.unwrap_or(0);
    let prev_i = prev.int_value.unwrap_or(0);
    match relative_change(cur_i, prev_i) {
        Some((n, d)) => match round_change(n, d) {
            Some(s) => {
                if let Ok(f) = s.parse::<f64>() {
                    out["change"] = json!(f);
                } else {
                    out["change"] = json!(s);
                }
            }
            None => {
                out["change"] = Value::Null;
                out["change_reason"] = json!(ChangeReason::NoBaseline.as_str());
            }
        },
        None => {
            out["change"] = Value::Null;
            out["change_reason"] = json!(ChangeReason::NoBaseline.as_str());
        }
    }
}

fn attach_fraction_previous(out: &mut Value, cur: &MetricValue, prev: &MetricValue) {
    match (&prev.value, prev.reason) {
        (Some(v), None) => {
            if let Ok(f) = v.parse::<f64>() {
                out["previous"] = json!(f);
            } else {
                out["previous"] = json!(v);
            }
            if let (Some(n), Some(d)) = (prev.numerator, prev.denominator) {
                out["previous_numerator"] = json!(n);
                out["previous_denominator"] = json!(d);
                if d < LOW_SAMPLE {
                    out["low_sample"] = json!(true);
                }
            }
        }
        (_, Some(reason)) => {
            out["previous"] = Value::Null;
            out["previous_reason"] = json!(reason.as_str());
            if reason == NullReason::NoDenominator
                && let (Some(n), Some(d)) = (prev.numerator, prev.denominator)
            {
                out["previous_numerator"] = json!(n);
                out["previous_denominator"] = json!(d);
            }
        }
        _ => {
            out["previous"] = Value::Null;
            out["previous_reason"] = json!(NullReason::NoDenominator.as_str());
        }
    }

    if cur.value.is_none() {
        out["change"] = Value::Null;
        out["change_reason"] = json!(ChangeReason::NoValue.as_str());
        return;
    }
    if prev.value.is_none() {
        out["change"] = Value::Null;
        out["change_reason"] = json!(ChangeReason::NoBaseline.as_str());
        return;
    }
    let cn = cur.numerator.unwrap_or(0);
    let cd = cur.denominator.unwrap_or(0);
    let pn = prev.numerator.unwrap_or(0);
    let pd = prev.denominator.unwrap_or(0);
    if pd == 0 || cd == 0 {
        out["change"] = Value::Null;
        out["change_reason"] = json!(ChangeReason::NoBaseline.as_str());
        return;
    }
    match round_change(cn * pd - pn * cd, cd * pd) {
        Some(s) => {
            if let Ok(f) = s.parse::<f64>() {
                out["change"] = json!(f);
            } else {
                out["change"] = json!(s);
            }
        }
        None => {
            out["change"] = Value::Null;
            out["change_reason"] = json!(ChangeReason::NoBaseline.as_str());
        }
    }
}

/// Lookup key into `agg_dim_daily` / F dim cells for one goal match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalDimKey {
    pub dimension: &'static str,
    pub value: String,
    pub source_class: &'static str,
    pub pageview: bool,
    pub trusted_server: bool,
}

impl GoalDimKey {
    /// The goal's cell of `agg_dim_daily` / F: `dimension = value` of its
    /// `source_class` (case-sensitive path).
    pub fn is_goal_cell(&self, source_class: &str, value: &str) -> bool {
        source_class == self.source_class && value == self.value
    }

    /// One metric event that `fold_goal_side` counts: it lands in the goal's
    /// cell and in the counter the goal reads — `pageviews` for a pageview
    /// goal, `events` otherwise.
    pub fn counts_event(&self, event: &metrilark_metrics::RawEvent) -> bool {
        metrilark_metrics::event_dim_value(event, self.dimension).is_some_and(|value| {
            self.is_goal_cell(event.source_class.as_str(), &value)
                && metrilark_metrics::is_pageview_event(event) == self.pageview
        })
    }
}

/// Parse OpenAPI-shaped goal `match` jsonb into a dim key.
pub fn goal_dim_key(match_obj: &Value) -> Option<GoalDimKey> {
    let kind = match_obj.get("type")?.as_str()?;
    match kind {
        "pageview" => {
            let path = match_obj.get("path")?.as_str()?.to_string();
            Some(GoalDimKey {
                dimension: "path",
                value: path,
                source_class: "public_browser",
                pageview: true,
                trusted_server: false,
            })
        }
        "event" => {
            let name = match_obj.get("name")?.as_str()?.to_string();
            let class = match_obj
                .get("source_class")
                .and_then(Value::as_str)
                .unwrap_or("public_browser");
            let trusted = class == "trusted_server";
            Some(GoalDimKey {
                dimension: "name",
                value: name,
                source_class: if trusted {
                    "trusted_server"
                } else {
                    "public_browser"
                },
                pageview: false,
                trusted_server: trusted,
            })
        }
        _ => None,
    }
}

/// One dim cell carrying `source_class` (agg_dim_daily / F).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalDimCell {
    pub analytic_date: chrono::NaiveDate,
    pub source_class: String,
    pub value: String,
    pub events: u64,
    pub pageviews: u64,
    /// Visitor-days with any event of the value: an event goal's numerator.
    pub visitor_days: u64,
    /// Visitor-days with a pageview of the value: a pageview goal's
    /// numerator — another event on the goal's page does not convert.
    pub pageview_visitor_days: u64,
}

/// Sum matching goal cells: exact value + source_class (case-sensitive path).
pub fn fold_goal_side(
    cells: &[GoalDimCell],
    key: &GoalDimKey,
    days: &[chrono::NaiveDate],
    unavailable: bool,
) -> GoalSide {
    if unavailable {
        return GoalSide {
            unavailable: true,
            ..GoalSide::default()
        };
    }
    let day_set: std::collections::BTreeSet<_> = days.iter().copied().collect();
    let mut events = 0u64;
    let mut converted = 0u64;
    for cell in cells {
        if !day_set.contains(&cell.analytic_date) {
            continue;
        }
        if !key.is_goal_cell(&cell.source_class, &cell.value) {
            continue;
        }
        let (cell_events, cell_converted) = if key.pageview {
            (cell.pageviews, cell.pageview_visitor_days)
        } else {
            (cell.events, cell.visitor_days)
        };
        events = events.saturating_add(cell_events);
        if !key.trusted_server {
            converted = converted.saturating_add(cell_converted);
        }
    }
    GoalSide {
        goal_events: events,
        converted_visitor_days: converted,
        unavailable: false,
    }
}

#[cfg(test)]
mod tests;
