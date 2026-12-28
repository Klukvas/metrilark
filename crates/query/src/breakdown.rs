//! Period breakdown fold, rank, search and assemble (ADR-0006 §8, metrics.md).

use crate::compare::{CompareMode, relative_change};
use crate::dimensions::{DimensionScope, scope_of};
use crate::overview::{ChangeReason, NullReason, mark_previous_low_sample, scaled_json};
use crate::values::{round_change, round_ratio};
use metrilark_metrics::{AggDimRow, SourceClass};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Marker stored in `agg_dim_daily.value` for the daily top-K tail.
pub const OTHER_VALUE: &str = "(other)";

const LOW_SAMPLE: i128 = 30;

/// The one dimension with `time_on_page`: engaged time belongs to a pageview
/// and is broken down by its page only (metrics.md «Метрики», ADR-0011).
const TIME_ON_PAGE_DIMENSION: &str = "path";
/// `time_on_page` numerators are kept in milliseconds and leave in seconds.
const MILLIS_PER_SECOND: i128 = 1_000;

/// Additive counters for one dimension value (one day or period cell).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DimTotals {
    /// Browser events other than `pageview` (metrics.md `events`).
    pub events: u64,
    pub pageviews: u64,
    pub visits: u64,
    pub visit_pageviews: u64,
    pub bounces: u64,
    pub duration_us: u64,
    pub visitor_days: u64,
    /// Engaged time of the cell's pageviews, ms (`time_on_page` numerator).
    pub engaged_ms: u64,
    /// The cell's pageviews with a report (`time_on_page` denominator).
    pub engaged_pageviews: u64,
    /// Events that rank the value (ADR-0006 §8 counts every event) but are
    /// not its shown counters: `trusted_server` cells ([`Self::of_class`];
    /// server events never share a label with browser ones, metrics.md
    /// «Популяции»).
    pub rank_only_events: u64,
}

impl DimTotals {
    pub fn saturating_add(self, other: Self) -> Self {
        Self {
            events: self.events.saturating_add(other.events),
            pageviews: self.pageviews.saturating_add(other.pageviews),
            visits: self.visits.saturating_add(other.visits),
            visit_pageviews: self.visit_pageviews.saturating_add(other.visit_pageviews),
            bounces: self.bounces.saturating_add(other.bounces),
            duration_us: self.duration_us.saturating_add(other.duration_us),
            visitor_days: self.visitor_days.saturating_add(other.visitor_days),
            engaged_ms: self.engaged_ms.saturating_add(other.engaged_ms),
            engaged_pageviews: self
                .engaged_pageviews
                .saturating_add(other.engaged_pageviews),
            rank_only_events: self.rank_only_events.saturating_add(other.rank_only_events),
        }
    }

    /// Ranking key: every event of the value, ADR-0006 §8.
    pub fn event_count(self) -> u64 {
        self.events
            .saturating_add(self.pageviews)
            .saturating_add(self.rank_only_events)
    }

    pub fn is_zero(self) -> bool {
        self == Self::default()
    }

    /// Any counter a row shows; rank-only events are not shown.
    pub fn has_shown_counters(self) -> bool {
        Self {
            rank_only_events: 0,
            ..self
        } != Self::default()
    }

    /// Counters of one stored or F cell of `source_class`: a `trusted_server`
    /// cell only ranks its value — server events are never `events`
    /// (metrics.md «Популяции»).
    pub fn of_class(source_class: SourceClass, counts: Self) -> Self {
        match source_class {
            SourceClass::TrustedServer => Self {
                rank_only_events: counts.events,
                ..Self::default()
            },
            SourceClass::PublicBrowser => Self {
                rank_only_events: 0,
                ..counts
            },
        }
    }
}

impl From<&AggDimRow> for DimTotals {
    fn from(row: &AggDimRow) -> Self {
        Self::of_class(
            row.source_class,
            Self {
                events: row.events,
                pageviews: row.pageviews,
                visits: row.visits,
                visit_pageviews: row.visit_pageviews,
                bounces: row.bounces,
                duration_us: row.duration_us,
                visitor_days: row.visitor_days,
                engaged_ms: row.engaged_ms,
                engaged_pageviews: row.engaged_pageviews,
                rank_only_events: 0,
            },
        )
    }
}

/// One day's dimension rows after source_class collapse (value → totals).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DayDimRows {
    /// Named values and daily `(other)` keyed by stored string (`""` = null).
    pub by_value: BTreeMap<String, DimTotals>,
}

impl DayDimRows {
    pub fn push(&mut self, value: String, totals: DimTotals) {
        let entry = self.by_value.entry(value).or_default();
        *entry = entry.saturating_add(totals);
    }

    /// Full-day top-K left a tail — even when cut metrics for `(other)` are zero.
    pub fn has_daily_other(&self) -> bool {
        self.by_value.contains_key(OTHER_VALUE)
    }

    /// Named v′ keys from a full day (excludes `(other)`).
    pub fn named_values(&self) -> BTreeSet<String> {
        self.by_value
            .keys()
            .filter(|k| k.as_str() != OTHER_VALUE)
            .cloned()
            .collect()
    }

    /// Ensure `(other)` is present so `daily_tail_folded` survives a zero cut tail.
    pub fn mark_daily_other(&mut self) {
        self.by_value.entry(OTHER_VALUE.to_string()).or_default();
    }
}

/// Re-attribute cut-day cells with full-day top-K identity (metrics.md / ADR-0006 §8).
///
/// Prefer running shared F with a forced kept set; this helper covers the case
/// where cut cells were already folded and only named keys need remapping.
pub fn apply_day_identity(identity: &DayDimRows, cut: &DayDimRows) -> DayDimRows {
    let kept = identity.named_values();
    let mut out = DayDimRows::default();
    for (value, totals) in &cut.by_value {
        if value == OTHER_VALUE {
            // Cut-local tail: cannot split back into named keys — keep as other.
            out.push(OTHER_VALUE.to_string(), *totals);
            continue;
        }
        if kept.contains(value) {
            out.push(value.clone(), *totals);
        } else {
            out.push(OTHER_VALUE.to_string(), *totals);
        }
    }
    if identity.has_daily_other() {
        out.mark_daily_other();
    }
    out
}

/// Folded period breakdown before JSON assemble.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakdownFold {
    /// Ranked named rows (empty string = null). `(other)` never appears here.
    pub rows: Vec<(String, DimTotals)>,
    /// Period `(other)` leftovers, if any.
    pub other: Option<DimTotals>,
    pub truncated: bool,
    pub daily_tail_folded: bool,
}

/// Compare two dimension values: events desc, then key asc; empty/`null` after keys.
pub fn cmp_dim_keys(a: &str, b: &str, count_a: u64, count_b: u64) -> std::cmp::Ordering {
    count_b.cmp(&count_a).then_with(|| {
        let a_null = a.is_empty();
        let b_null = b.is_empty();
        match (a_null, b_null) {
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            _ => a.as_bytes().cmp(b.as_bytes()),
        }
    })
}

pub(crate) fn search_matches(value: &str, search: &str) -> bool {
    // OpenAPI: substring, case-insensitive, like `contains`.
    let needle = search.to_lowercase();
    value.to_lowercase().contains(&needle)
}

/// Fold daily slices into period top-`limit` + `(other)`.
///
/// `search` matches **named** folded values (`v′`) only: daily `(other)` is
/// excluded from both rows and `other` when search is set (metrics.md).
pub fn fold_breakdown(days: &[DayDimRows], limit: usize, search: Option<&str>) -> BreakdownFold {
    let daily_tail_folded = days.iter().any(DayDimRows::has_daily_other);

    let mut named: BTreeMap<String, DimTotals> = BTreeMap::new();
    let mut daily_other = DimTotals::default();
    for day in days {
        for (value, totals) in &day.by_value {
            if value == OTHER_VALUE {
                daily_other = daily_other.saturating_add(*totals);
            } else {
                let entry = named.entry(value.clone()).or_default();
                *entry = entry.saturating_add(*totals);
            }
        }
    }

    let mut ranked: Vec<(String, DimTotals)> = named.into_iter().collect();
    if let Some(q) = search {
        ranked.retain(|(v, _)| search_matches(v, q));
    }
    ranked.sort_by(|(a, ta), (b, tb)| cmp_dim_keys(a, b, ta.event_count(), tb.event_count()));

    let limit = limit.max(1);
    let truncated = ranked.len() > limit;
    let mut rows = Vec::new();
    let mut leftover = DimTotals::default();
    for (i, (value, totals)) in ranked.into_iter().enumerate() {
        if i < limit {
            rows.push((value, totals));
        } else {
            leftover = leftover.saturating_add(totals);
        }
    }

    let mut other = leftover;
    // Without search, daily tail contributes to period `(other)`.
    if search.is_none() {
        other = other.saturating_add(daily_other);
    }

    // The row exists whenever a value is left out — by the limit or by a
    // day's top-K — even with zero counters (`search` keeps the daily tail
    // out of it; metrics.md «Разбивки и дневной хвост», 3-10 B3).
    let other = (truncated || daily_tail_folded).then_some(other);

    BreakdownFold {
        rows,
        other,
        truncated,
        daily_tail_folded,
    }
}

/// Whether visit / visitor-day metrics must be null in period `(other)`.
pub fn other_nulls_visit_metrics(dimension: &str) -> bool {
    matches!(scope_of(dimension), Some(DimensionScope::Event))
}

#[derive(Debug, Clone, Copy)]
struct CellSide {
    totals: DimTotals,
    unavailable: bool,
    /// Force visit-level nulls (`not_available_for_other`).
    force_other_null: bool,
}

/// Assemble `data.breakdown` JSON object.
#[allow(clippy::too_many_arguments)]
pub fn assemble_breakdown(
    dimension: &str,
    limit: u32,
    current: &BreakdownFold,
    previous: Option<&BreakdownFold>,
    compare: CompareMode,
    incomplete_baseline: bool,
    matches_project_timezone: bool,
    unavailable: bool,
    previous_unavailable: bool,
) -> Value {
    let scope = match scope_of(dimension) {
        Some(DimensionScope::Event) => "event",
        Some(DimensionScope::Visit) => "visit",
        None => "event",
    };
    let null_visit_in_other = other_nulls_visit_metrics(dimension);

    let prev_named: BTreeMap<&str, DimTotals> = previous
        .map(|p| p.rows.iter().map(|(v, t)| (v.as_str(), *t)).collect())
        .unwrap_or_default();
    let prev_other = previous.and_then(|p| p.other);
    let shown: std::collections::BTreeSet<&str> =
        current.rows.iter().map(|(v, _)| v.as_str()).collect();

    // Previous remainder not shown in current rows folds into other.previous.
    let mut prev_other_side = prev_other.unwrap_or_default();
    if let Some(prev) = previous {
        for (v, t) in &prev.rows {
            if !shown.contains(v.as_str()) {
                prev_other_side = prev_other_side.saturating_add(*t);
            }
        }
        // Previous daily-tail contribution already sits in prev.other when
        // search was absent; with search, prev.other excludes it by fold rules.
    }

    let rows: Vec<Value> = current
        .rows
        .iter()
        .map(|(value, totals)| {
            let cur = CellSide {
                totals: *totals,
                unavailable,
                force_other_null: false,
            };
            let prev = match compare {
                CompareMode::None => None,
                CompareMode::PreviousPeriod => {
                    let t = prev_named.get(value.as_str()).copied().unwrap_or_default();
                    Some(CellSide {
                        totals: t,
                        unavailable: previous_unavailable,
                        force_other_null: false,
                    })
                }
            };
            breakdown_row(
                dimension,
                value,
                cur,
                prev,
                compare,
                incomplete_baseline,
                matches_project_timezone,
            )
        })
        .collect();

    // The previous remainder alone still makes the row (metrics.md
    // «Разбивки»: «Остаток прошлого периода… также входит в `other`»), when
    // it has something to show: a remainder of server events only would be
    // a row of zeros.
    let previous_remainder =
        compare == CompareMode::PreviousPeriod && prev_other_side.has_shown_counters();
    let current_other = current
        .other
        .or_else(|| previous_remainder.then(DimTotals::default));
    let other = current_other.map(|totals| {
        let cur = CellSide {
            totals,
            unavailable,
            force_other_null: null_visit_in_other,
        };
        let prev = match compare {
            CompareMode::None => None,
            CompareMode::PreviousPeriod => Some(CellSide {
                totals: prev_other_side,
                unavailable: previous_unavailable,
                force_other_null: null_visit_in_other,
            }),
        };
        breakdown_row(
            dimension,
            OTHER_VALUE,
            cur,
            prev,
            compare,
            incomplete_baseline,
            matches_project_timezone,
        )
    });

    json!({
        "dimension": dimension,
        "scope": scope,
        "limit": limit,
        "truncated": current.truncated,
        "daily_tail_folded": current.daily_tail_folded,
        "rows": rows,
        "other": other,
    })
}

/// The metrics of a row, in the order of OpenAPI `BreakdownRow`.
fn row_metric_keys(dimension: &str) -> Vec<&'static str> {
    let mut keys = vec!["visitors", "visits", "pageviews", "events", "bounce_rate"];
    if dimension == TIME_ON_PAGE_DIMENSION {
        keys.push("time_on_page");
    }
    keys
}

fn breakdown_row(
    dimension: &str,
    value: &str,
    current: CellSide,
    previous: Option<CellSide>,
    compare: CompareMode,
    incomplete_baseline: bool,
    matches_project_timezone: bool,
) -> Value {
    let metrics: Vec<Value> = row_metric_keys(dimension)
        .into_iter()
        .map(|key| {
            metric_json(
                key,
                current,
                previous,
                compare,
                incomplete_baseline,
                matches_project_timezone,
            )
        })
        .collect();
    let api_value = if value.is_empty() {
        Value::Null
    } else {
        json!(value)
    };
    json!({
        "value": api_value,
        "metrics": metrics,
    })
}

fn metric_json(
    key: &str,
    current: CellSide,
    previous: Option<CellSide>,
    compare: CompareMode,
    incomplete_baseline: bool,
    matches_project_timezone: bool,
) -> Value {
    let cur = side_value(key, current, matches_project_timezone);
    let mut out = base_metric(key, &cur);
    if compare == CompareMode::None {
        return out;
    }
    let change_kind = if key == "bounce_rate" {
        "absolute"
    } else {
        "relative"
    };
    out["change_kind"] = json!(change_kind);

    if incomplete_baseline {
        out["previous"] = Value::Null;
        out["change"] = Value::Null;
        out["change_reason"] = json!(ChangeReason::IncompleteBaseline.as_str());
        return out;
    }

    let prev_side = previous.unwrap_or(CellSide {
        totals: DimTotals::default(),
        unavailable: false,
        force_other_null: current.force_other_null,
    });
    let prev = side_value(key, prev_side, matches_project_timezone);
    attach_previous(&mut out, key, &cur, &prev);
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

fn side_value(key: &str, side: CellSide, matches_project_timezone: bool) -> MetricValue {
    if side.unavailable {
        return MetricValue {
            value: None,
            reason: Some(NullReason::DataUnavailable),
            numerator: None,
            denominator: None,
            int_value: None,
        };
    }
    let visit_level = matches!(key, "visitors" | "visits" | "bounce_rate");
    if side.force_other_null && visit_level {
        return MetricValue {
            value: None,
            reason: Some(NullReason::NotAvailableForOther),
            numerator: None,
            denominator: None,
            int_value: None,
        };
    }
    let t = side.totals;
    match key {
        "visitors" => {
            if !matches_project_timezone {
                return MetricValue {
                    value: None,
                    reason: Some(NullReason::TimezoneDiffers),
                    numerator: None,
                    denominator: None,
                    int_value: None,
                };
            }
            MetricValue {
                value: Some(t.visitor_days.to_string()),
                reason: None,
                numerator: None,
                denominator: None,
                int_value: Some(t.visitor_days as i128),
            }
        }
        "visits" => counter(t.visits),
        "pageviews" => counter(t.pageviews),
        "events" => counter(t.events),
        "bounce_rate" => {
            let num = t.bounces as i128;
            let den = t.visits as i128;
            if den == 0 {
                MetricValue {
                    value: None,
                    reason: Some(NullReason::NoDenominator),
                    numerator: Some(num),
                    denominator: Some(0),
                    int_value: None,
                }
            } else {
                MetricValue {
                    value: round_ratio(num, den, 4),
                    reason: None,
                    numerator: Some(num),
                    denominator: Some(den),
                    int_value: None,
                }
            }
        }
        "time_on_page" => mean_seconds(t),
        _ => counter(0),
    }
}

/// Mean engaged seconds per reported pageview; the numerator stays in ms so
/// every change is exact. No report is `no_denominator`, never 0.
fn mean_seconds(t: DimTotals) -> MetricValue {
    let num = i128::from(t.engaged_ms);
    let den = i128::from(t.engaged_pageviews);
    MetricValue {
        value: round_ratio(num, den * MILLIS_PER_SECOND, 4),
        reason: (den == 0).then_some(NullReason::NoDenominator),
        numerator: Some(num),
        denominator: Some(den),
        int_value: None,
    }
}

/// Metrics sent with their exact numerator and denominator.
fn is_ratio(key: &str) -> bool {
    matches!(key, "bounce_rate" | "time_on_page")
}

/// The numerator in the metric's unit.
fn wire_numerator(key: &str, numerator: i128) -> Value {
    match key {
        "time_on_page" => scaled_json(numerator, MILLIS_PER_SECOND),
        _ => json!(numerator),
    }
}

fn counter(n: u64) -> MetricValue {
    MetricValue {
        value: Some(n.to_string()),
        reason: None,
        numerator: None,
        denominator: None,
        int_value: Some(n as i128),
    }
}

fn base_metric(key: &str, cur: &MetricValue) -> Value {
    let unit = match key {
        "visitors" => "visitor_days",
        "bounce_rate" => "fraction",
        "time_on_page" => "seconds",
        _ => "count",
    };
    let estimate = matches!(key, "visitors" | "visits" | "bounce_rate" | "time_on_page");
    let mut out = json!({
        "key": key,
        "unit": unit,
        "estimate": estimate,
        "suppressed": false,
    });
    if key == "visitors" && cur.reason.is_none() {
        out["basis"] = json!("daily_unique_sum");
    }
    // Visitors keep basis even when null for other (golden 33).
    if key == "visitors" && cur.reason == Some(NullReason::NotAvailableForOther) {
        out["basis"] = json!("daily_unique_sum");
    }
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
    if let (Some(n), Some(d)) = (cur.numerator, cur.denominator)
        && is_ratio(key)
    {
        match cur.reason {
            None | Some(NullReason::NoDenominator) => {
                out["numerator"] = wire_numerator(key, n);
                out["denominator"] = json!(d);
                out["low_sample"] = json!(d < LOW_SAMPLE);
            }
            _ => {}
        }
    }
    out
}

fn attach_previous(out: &mut Value, key: &str, cur: &MetricValue, prev: &MetricValue) {
    match (&prev.value, prev.reason) {
        (Some(v), None) => {
            if let Some(i) = prev.int_value {
                out["previous"] = json!(i);
            } else if let Ok(f) = v.parse::<f64>() {
                out["previous"] = json!(f);
            } else {
                out["previous"] = json!(v);
            }
            if let (Some(n), Some(d)) = (prev.numerator, prev.denominator)
                && is_ratio(key)
            {
                out["previous_numerator"] = wire_numerator(key, n);
                out["previous_denominator"] = json!(d);
                if key == "time_on_page" {
                    mark_previous_low_sample(out, d);
                } else if d < LOW_SAMPLE {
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
                out["previous_numerator"] = wire_numerator(key, n);
                out["previous_denominator"] = json!(d);
                if key == "time_on_page" {
                    mark_previous_low_sample(out, d);
                }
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

    let change = match key {
        "bounce_rate" => {
            let cn = cur.numerator.unwrap_or(0);
            let cd = cur.denominator.unwrap_or(0);
            let pn = prev.numerator.unwrap_or(0);
            let pd = prev.denominator.unwrap_or(0);
            if pd == 0 || cd == 0 {
                out["change"] = Value::Null;
                out["change_reason"] = json!(ChangeReason::NoBaseline.as_str());
                return;
            }
            round_change(cn * pd - pn * cd, cd * pd)
        }
        "time_on_page" => {
            // Relative on exact means: (cn/cd − pn/pd) / (pn/pd); both sides
            // have a denominator here, a previous mean of 0 has no baseline.
            let mean = |side: &MetricValue| (side.numerator, side.denominator);
            match (mean(cur), mean(prev)) {
                ((Some(cn), Some(cd)), (Some(pn), Some(pd))) if pn != 0 => {
                    round_change(cn * pd - pn * cd, pn * cd)
                }
                _ => None,
            }
        }
        _ => {
            let cur_i = cur.int_value.unwrap_or(0);
            let prev_i = prev.int_value.unwrap_or(0);
            match relative_change(cur_i, prev_i) {
                Some((n, d)) => round_change(n, d),
                None => {
                    out["change"] = Value::Null;
                    out["change_reason"] = json!(ChangeReason::NoBaseline.as_str());
                    return;
                }
            }
        }
    };

    match change {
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

#[cfg(test)]
#[path = "breakdown_other_tests.rs"]
mod other_tests;

#[cfg(test)]
#[path = "breakdown_time_on_page_tests.rs"]
mod time_on_page_tests;

#[cfg(test)]
mod tests;
