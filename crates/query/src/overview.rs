//! Overview KPI assembly (metrics.md «Метрики» / «Сравнение периодов»).

use crate::compare::{
    CompareMode, PreviousPeriod, absolute_change, previous_period, relative_change,
};
use crate::period::{Period, is_current_interval_incomplete};
use crate::values::{round_change, round_ratio};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use metrilark_metrics::DayTotals;
use serde_json::{Value, json};

const LOW_SAMPLE: i128 = 30;

/// `visit_duration` numerators are kept in microseconds: means are exact
/// rationals of `duration_us`, not of whole seconds (metrics.md «Формат значений»).
const MICROS_PER_SECOND: i128 = 1_000_000;

/// Null reason for a metric value (priority applied by callers).
///
/// metrics.md: `data_unavailable` → `no_visitor_identity` →
/// `timezone_differs_from_project` → `no_denominator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NullReason {
    DataUnavailable,
    /// Server goal / no visitor identity on trusted_server events.
    NoVisitorIdentity,
    TimezoneDiffers,
    NoDenominator,
    /// Visit / visitor-day metric in period `(other)` for an event dimension.
    NotAvailableForOther,
}

impl NullReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DataUnavailable => "data_unavailable",
            Self::NoVisitorIdentity => "no_visitor_identity",
            Self::TimezoneDiffers => "timezone_differs_from_project",
            Self::NoDenominator => "no_denominator",
            Self::NotAvailableForOther => "not_available_for_other",
        }
    }
}

/// Change null reason (metrics.md priority incomplete_baseline → no_value → no_baseline).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeReason {
    IncompleteBaseline,
    NoValue,
    NoBaseline,
}

impl ChangeReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IncompleteBaseline => "incomplete_baseline",
            Self::NoValue => "no_value",
            Self::NoBaseline => "no_baseline",
        }
    }
}

/// Inputs for one side of the comparison (current or previous).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SideTotals {
    pub totals: DayTotals,
    pub unavailable: bool,
}

impl SideTotals {
    pub fn zero() -> Self {
        Self {
            totals: DayTotals::default(),
            unavailable: false,
        }
    }
}

/// Build the ordered overview `data.metrics` array.
pub fn assemble_metrics(
    current: SideTotals,
    previous: Option<SideTotals>,
    compare: CompareMode,
    incomplete_baseline: bool,
    matches_project_timezone: bool,
) -> Vec<Value> {
    let keys = [
        "visitors",
        "visits",
        "pageviews",
        "events",
        "server_events",
        "views_per_visit",
        "bounce_rate",
        "visit_duration",
    ];
    keys.iter()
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
        .collect()
}

pub(crate) fn metric_json(
    key: &str,
    current: SideTotals,
    previous: Option<SideTotals>,
    compare: CompareMode,
    incomplete_baseline: bool,
    matches_project_timezone: bool,
) -> Value {
    let cur = side_value(key, current, matches_project_timezone);
    let mut out = base_metric(key, &cur);

    if compare == CompareMode::None {
        return out;
    }

    let change_kind = match key {
        "bounce_rate" | "conversion_rate" => "absolute",
        _ => "relative",
    };
    out["change_kind"] = json!(change_kind);

    if incomplete_baseline {
        out["previous"] = Value::Null;
        out["change"] = Value::Null;
        out["change_reason"] = json!(ChangeReason::IncompleteBaseline.as_str());
        return out;
    }

    let prev_side = previous.unwrap_or_else(SideTotals::zero);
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
    /// The wire numerator is `numerator / numerator_scale` (µs → seconds for
    /// `visit_duration`, 1 elsewhere); the scale cancels in every change.
    numerator_scale: i128,
    /// Exact integer for counters / visitor_days (avoids string parse).
    int_value: Option<i128>,
}

impl MetricValue {
    fn null(reason: NullReason) -> Self {
        Self {
            value: None,
            reason: Some(reason),
            numerator: None,
            denominator: None,
            numerator_scale: 1,
            int_value: None,
        }
    }
}

fn side_value(key: &str, side: SideTotals, matches_project_timezone: bool) -> MetricValue {
    if side.unavailable {
        return MetricValue::null(NullReason::DataUnavailable);
    }
    let t = side.totals;
    match key {
        "visitors" => {
            if !matches_project_timezone {
                return MetricValue::null(NullReason::TimezoneDiffers);
            }
            counter(t.visitors)
        }
        "visits" => counter(t.visits),
        "pageviews" => counter(t.pageviews),
        "events" => counter(t.events),
        "server_events" => counter(t.server_events),
        "views_per_visit" => ratio(t.visit_pageviews as i128, t.visits as i128, 1),
        "bounce_rate" => ratio(t.bounces as i128, t.visits as i128, 1),
        // Mean seconds of exact microseconds (golden 35: 1 µs → 0.000001).
        "visit_duration" => ratio(t.duration_us as i128, t.visits as i128, MICROS_PER_SECOND),
        _ => counter(0),
    }
}

fn counter(n: u64) -> MetricValue {
    MetricValue {
        value: Some(n.to_string()),
        reason: None,
        numerator: None,
        denominator: None,
        numerator_scale: 1,
        int_value: Some(n as i128),
    }
}

/// `num / scale` over `den`; `scale` is the unit of `num` (1 or µs per second).
fn ratio(num: i128, den: i128, scale: i128) -> MetricValue {
    let value = den
        .checked_mul(scale)
        .and_then(|scaled| round_ratio(num, scaled, 4));
    MetricValue {
        reason: (den == 0).then_some(NullReason::NoDenominator),
        value,
        numerator: Some(num),
        denominator: Some(den),
        numerator_scale: scale,
        int_value: None,
    }
}

/// Decimal `num / scale` as a JSON number: an integer when whole.
///
/// A fraction goes through `f64`: the workspace's `serde_json` has no
/// `arbitrary_precision` (enabling it would change number handling in
/// every crate, the RFC 8785 payload canonicalizer of ingestion included),
/// and a `Value` cannot hold more digits. Up to 15 significant digits round
/// trip exactly — a `visit_duration` numerator below 10⁹ s keeps every
/// microsecond; above that it is the nearest double (relative error below
/// 1.2·10⁻¹⁶), whole seconds stay exact up to 2⁵³. `value` (4 decimals)
/// is unaffected.
pub(crate) fn scaled_json(num: i128, scale: i128) -> Value {
    if scale <= 1 || num % scale == 0 {
        return json!(num / scale.max(1));
    }
    let digits = scale.ilog10() as usize;
    let text = format!(
        "{}{}.{:0digits$}",
        if num < 0 { "-" } else { "" },
        num.unsigned_abs() / scale.unsigned_abs(),
        num.unsigned_abs() % scale.unsigned_abs(),
    );
    text.parse::<f64>().map_or(Value::Null, |f| json!(f))
}

/// `ReportMetric.unit` of a metric key (metrics.md «Метрики»).
pub(crate) fn metric_unit(key: &str) -> &'static str {
    match key {
        "visitors" => "visitor_days",
        "views_per_visit" => "ratio",
        "bounce_rate" | "conversion_rate" => "fraction",
        "visit_duration" => "seconds",
        _ => "count",
    }
}

/// `ReportMetric.estimate`: visitor- and visit-level metrics are estimates.
pub(crate) fn metric_estimate(key: &str) -> bool {
    matches!(
        key,
        "visitors"
            | "visits"
            | "views_per_visit"
            | "bounce_rate"
            | "visit_duration"
            | "conversion_rate"
    )
}

fn base_metric(key: &str, cur: &MetricValue) -> Value {
    let mut out = json!({
        "key": key,
        "unit": metric_unit(key),
        "estimate": metric_estimate(key),
        "suppressed": false,
    });
    // Visitors keep their basis when null too (golden 04, as breakdown 33).
    if key == "visitors" {
        out["basis"] = json!("daily_unique_sum");
    }
    match (&cur.value, cur.reason) {
        (Some(v), None) => {
            if let Some(i) = cur.int_value {
                out["value"] = json!(i);
            } else if let Ok(f) = v.parse::<f64>() {
                // JSON number; schemas accept number. Keep 4-dp string parsed.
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
    if let (Some(n), Some(d)) = (cur.numerator, cur.denominator) {
        // Only attach for ratios/fractions; and for no_denominator keep them.
        if matches!(
            key,
            "views_per_visit" | "bounce_rate" | "visit_duration" | "conversion_rate"
        ) {
            match cur.reason {
                None | Some(NullReason::NoDenominator) => {
                    out["numerator"] = scaled_json(n, cur.numerator_scale);
                    out["denominator"] = json!(d);
                    out["low_sample"] = json!(d < LOW_SAMPLE);
                }
                _ => {}
            }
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
                && matches!(
                    key,
                    "views_per_visit" | "bounce_rate" | "visit_duration" | "conversion_rate"
                )
            {
                out["previous_numerator"] = scaled_json(n, prev.numerator_scale);
                out["previous_denominator"] = json!(d);
                mark_previous_low_sample(out, d);
            }
        }
        (_, Some(reason)) => {
            out["previous"] = Value::Null;
            out["previous_reason"] = json!(reason.as_str());
            if reason == NullReason::NoDenominator
                && let (Some(n), Some(d)) = (prev.numerator, prev.denominator)
            {
                out["previous_numerator"] = scaled_json(n, prev.numerator_scale);
                out["previous_denominator"] = json!(d);
                mark_previous_low_sample(out, d);
            }
        }
        _ => {
            out["previous"] = Value::Null;
            out["previous_reason"] = json!(NullReason::NoDenominator.as_str());
        }
    }

    // change_reason priority: incomplete_baseline (handled earlier) → no_value → no_baseline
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
        "bounce_rate" | "conversion_rate" => {
            let cn = cur.numerator.unwrap_or(0);
            let cd = cur.denominator.unwrap_or(0);
            let pn = prev.numerator.unwrap_or(0);
            let pd = prev.denominator.unwrap_or(0);
            if pd == 0 || cd == 0 {
                out["change"] = Value::Null;
                out["change_reason"] = json!(ChangeReason::NoBaseline.as_str());
                return;
            }
            // absolute: cn/cd − pn/pd = (cn*pd − pn*cd) / (cd*pd)
            round_change(cn * pd - pn * cd, cd * pd)
        }
        "views_per_visit" | "visit_duration" => {
            let cn = cur.numerator.unwrap_or(0);
            let cd = cur.denominator.unwrap_or(0);
            let pn = prev.numerator.unwrap_or(0);
            let pd = prev.denominator.unwrap_or(0);
            if pn == 0 || pd == 0 || cd == 0 {
                out["change"] = Value::Null;
                out["change_reason"] = json!(ChangeReason::NoBaseline.as_str());
                return;
            }
            // relative on exact means: (cn/cd − pn/pd) / (pn/pd)
            round_change(cn * pd - pn * cd, pn * cd)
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

/// `low_sample` also when the previous denominator is under 30 — including
/// 0 of `no_denominator`. It travels with `numerator`/`denominator`, so a
/// current value without them (gap, foreign timezone) gets none
/// (metrics.md «Формат значений»).
pub(crate) fn mark_previous_low_sample(out: &mut Value, previous_denominator: i128) {
    if previous_denominator < LOW_SAMPLE && out.get("low_sample").is_some() {
        out["low_sample"] = json!(true);
    }
}

/// Sum day totals (visitors are summed as visitor-days).
pub fn sum_days(days: impl IntoIterator<Item = DayTotals>) -> DayTotals {
    days.into_iter()
        .fold(DayTotals::default(), DayTotals::saturating_add)
}

/// Comparison block + previous side for overview.
pub fn comparison_side(
    current: Period,
    report_tz: Tz,
    now: DateTime<Utc>,
    first_analytic_date: Option<NaiveDate>,
    compare: CompareMode,
) -> Option<PreviousPeriod> {
    if compare != CompareMode::PreviousPeriod {
        return None;
    }
    previous_period(current, report_tz, now, first_analytic_date)
}

pub fn period_incomplete(period: Period, report_tz: Tz, now: DateTime<Utc>) -> bool {
    is_current_interval_incomplete(period, report_tz, now)
}

/// Absolute delta helper kept for tests / ratios.
pub fn abs_delta(cur: i128, prev: i128) -> i128 {
    absolute_change(cur, prev)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn totals(parts: (u64, u64, u64, u64, u64, u64, u64, u64)) -> DayTotals {
        DayTotals {
            visitors: parts.0,
            visits: parts.1,
            pageviews: parts.2,
            events: parts.3,
            server_events: parts.4,
            visit_pageviews: parts.5,
            bounces: parts.6,
            duration_us: parts.7,
        }
    }

    #[test]
    fn counters_and_rates_basic() {
        let cur = SideTotals {
            totals: totals((1, 1, 3, 0, 0, 3, 0, 240_000_000)),
            unavailable: false,
        };
        let metrics = assemble_metrics(cur, None, CompareMode::None, false, true);
        assert_eq!(metrics.len(), 8);
        assert_eq!(metrics[0]["key"], "visitors");
        assert_eq!(metrics[0]["value"], 1);
        assert_eq!(metrics[2]["value"], 3);
        assert_eq!(metrics[5]["value"], 3.0); // views_per_visit 3/1
        assert_eq!(metrics[7]["value"], 240.0); // visit_duration seconds
        assert!(metrics[0].get("previous").is_none());
    }

    #[test]
    fn null_reason_priority_data_unavailable_over_timezone() {
        let cur = SideTotals {
            totals: DayTotals::default(),
            unavailable: true,
        };
        let metrics = assemble_metrics(cur, None, CompareMode::None, false, false);
        assert_eq!(metrics[0]["reason"], "data_unavailable");
        assert!(metrics[0].get("numerator").is_none());
    }

    #[test]
    fn timezone_differs_nulls_visitors_only() {
        let cur = SideTotals {
            totals: totals((5, 2, 4, 1, 0, 4, 1, 0)),
            unavailable: false,
        };
        let metrics = assemble_metrics(cur, None, CompareMode::None, false, false);
        assert_eq!(metrics[0]["reason"], "timezone_differs_from_project");
        assert_eq!(metrics[1]["value"], 2);
        assert_eq!(metrics[2]["value"], 4);
    }

    #[test]
    fn foreign_tz_compare_visitors_change_reason_no_value() {
        let cur = SideTotals {
            totals: totals((5, 2, 4, 1, 0, 4, 1, 0)),
            unavailable: false,
        };
        let prev = SideTotals {
            totals: totals((3, 1, 2, 0, 0, 2, 0, 0)),
            unavailable: false,
        };
        let metrics = assemble_metrics(cur, Some(prev), CompareMode::PreviousPeriod, false, false);
        assert_eq!(metrics[0]["reason"], "timezone_differs_from_project");
        assert!(metrics[0]["value"].is_null());
        assert!(metrics[0]["previous"].is_null());
        assert_eq!(metrics[0]["change_reason"], "no_value");
        // Non-visitor counters still compare.
        assert_eq!(metrics[1]["value"], 2);
        assert_eq!(metrics[1]["previous"], 1);
    }

    #[test]
    fn incomplete_baseline_sets_change_reason() {
        let cur = SideTotals {
            totals: totals((10, 10, 10, 0, 0, 10, 0, 0)),
            unavailable: false,
        };
        let prev = SideTotals {
            totals: totals((5, 5, 5, 0, 0, 5, 0, 0)),
            unavailable: false,
        };
        let metrics = assemble_metrics(cur, Some(prev), CompareMode::PreviousPeriod, true, true);
        assert!(metrics[0]["previous"].is_null());
        assert_eq!(metrics[0]["change_reason"], "incomplete_baseline");
        assert!(metrics[0].get("previous_reason").is_none());
    }

    #[test]
    fn previous_period_until_on_incomplete_today() {
        let current = Period {
            from: NaiveDate::from_ymd_opt(2026, 11, 11).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 11, 11).unwrap(),
        };
        let now = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
        let tz: Tz = "Etc/UTC".parse().unwrap();
        let prev =
            comparison_side(current, tz, now, None, CompareMode::PreviousPeriod).expect("prev");
        assert_eq!(
            prev.until,
            Some(Utc.with_ymd_and_hms(2026, 11, 10, 10, 0, 0).unwrap())
        );
    }

    #[test]
    fn no_denominator_keeps_numerator_fields() {
        let cur = SideTotals {
            totals: totals((0, 0, 0, 0, 0, 0, 0, 0)),
            unavailable: false,
        };
        let metrics = assemble_metrics(cur, None, CompareMode::None, false, true);
        let bounce = &metrics[6];
        assert!(bounce["value"].is_null());
        assert_eq!(bounce["reason"], "no_denominator");
        assert_eq!(bounce["numerator"], 0);
        assert_eq!(bounce["denominator"], 0);
    }

    #[test]
    fn relative_change_on_counters() {
        let cur = SideTotals {
            totals: totals((15, 10, 20, 0, 0, 20, 0, 0)),
            unavailable: false,
        };
        let prev = SideTotals {
            totals: totals((10, 5, 10, 0, 0, 10, 0, 0)),
            unavailable: false,
        };
        let metrics = assemble_metrics(cur, Some(prev), CompareMode::PreviousPeriod, false, true);
        // (15-10)/10 = 0.5
        assert_eq!(metrics[0]["previous"], 10);
        assert_eq!(metrics[0]["change"], 0.5);
    }

    #[test]
    fn visit_duration_is_exact_in_microseconds() {
        // 1.5 s over one visit: truncation to whole seconds gave 1.
        let cur = SideTotals {
            totals: totals((1, 1, 1, 0, 0, 1, 1, 1_500_000)),
            unavailable: false,
        };
        let metrics = assemble_metrics(cur, None, CompareMode::None, false, true);
        assert_eq!(metrics[7]["value"], 1.5);
        assert_eq!(metrics[7]["numerator"], 1.5);
        assert_eq!(metrics[7]["denominator"], 1);
        let whole = SideTotals {
            totals: totals((1, 2, 2, 0, 0, 2, 0, 240_000_000)),
            unavailable: false,
        };
        let metrics = assemble_metrics(whole, None, CompareMode::None, false, true);
        assert_eq!(metrics[7]["numerator"], 240, "whole seconds stay integers");
    }

    #[test]
    fn previous_zero_denominator_is_low_sample_only_beside_current_numbers() {
        let big = totals((40, 40, 40, 0, 0, 40, 20, 0));
        let empty = totals((0, 0, 0, 0, 0, 0, 0, 0));
        let current = SideTotals {
            totals: big,
            unavailable: false,
        };
        let previous = SideTotals {
            totals: empty,
            unavailable: false,
        };
        let metrics = assemble_metrics(
            current,
            Some(previous),
            CompareMode::PreviousPeriod,
            false,
            true,
        );
        assert_eq!(metrics[6]["previous_reason"], "no_denominator");
        assert_eq!(
            metrics[6]["low_sample"], true,
            "previous denominator 0 < 30"
        );
        let gap = SideTotals {
            totals: big,
            unavailable: true,
        };
        let small = SideTotals {
            totals: totals((2, 2, 2, 0, 0, 2, 1, 0)),
            unavailable: false,
        };
        let metrics = assemble_metrics(gap, Some(small), CompareMode::PreviousPeriod, false, true);
        assert_eq!(metrics[6]["reason"], "data_unavailable");
        assert!(metrics[6].get("low_sample").is_none());
        assert_eq!(metrics[6]["previous_denominator"], 2);
    }

    #[test]
    fn scaled_numerator_is_exact_up_to_fifteen_digits() {
        assert_eq!(
            scaled_json(999_999_999_999_999, 1_000_000),
            json!(999_999_999.999_999)
        );
        assert_eq!(
            scaled_json(999_999_999_999_999, 1_000_000).to_string(),
            "999999999.999999"
        );
        assert_eq!(
            scaled_json(9_007_199_254_740_992_000_000, 1_000_000).to_string(),
            "9007199254740992"
        );
    }
}
