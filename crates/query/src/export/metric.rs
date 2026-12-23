//! The long metric format of the export files: one record per metric with
//! `metric, unit, value, numerator, denominator, estimate, reason`, so a
//! share keeps its exact numerator and denominator and a null its reason.

use super::compose::{ComposeError, shape};
use super::csv::Cell;
use serde_json::Value;

/// The metric columns, in the README's order.
pub const METRIC_COLUMNS: [&str; 7] = [
    "metric",
    "unit",
    "value",
    "numerator",
    "denominator",
    "estimate",
    "reason",
];

/// The cells of one metric. A `ReportMetric` carries all of them; a time
/// series point takes `unit` and `estimate` from its `TimeseriesResult`
/// (`series`) and the metric's name from the caller (`key`).
pub fn metric_cells(
    metric: &Value,
    series: Option<&Value>,
    key: Option<&str>,
) -> Result<Vec<Cell>, ComposeError> {
    let owner = series.unwrap_or(metric);
    let name = match key {
        Some(key) => key,
        None => metric["key"].as_str().ok_or_else(|| shape("metric key"))?,
    };
    let unit = owner["unit"]
        .as_str()
        .ok_or_else(|| shape(format!("{name} unit")))?;
    let estimate = owner["estimate"]
        .as_bool()
        .ok_or_else(|| shape(format!("{name} estimate")))?;
    Ok(vec![
        Cell::text(name),
        Cell::text(unit),
        number(metric, "value", name)?,
        number(metric, "numerator", name)?,
        number(metric, "denominator", name)?,
        Cell::Bool(estimate),
        reason(metric, name)?,
    ])
}

/// A JSON number, or an empty cell for null and for an absent field.
fn number(metric: &Value, field: &str, name: &str) -> Result<Cell, ComposeError> {
    match metric.get(field) {
        None | Some(Value::Null) => Ok(Cell::Null),
        Some(Value::Number(value)) => Ok(Cell::Number(value.clone())),
        Some(_) => Err(shape(format!("{name} {field}"))),
    }
}

/// A null value keeps its reason; a value has none.
fn reason(metric: &Value, name: &str) -> Result<Cell, ComposeError> {
    match (metric.get("value"), metric.get("reason")) {
        (Some(Value::Null) | None, Some(Value::String(reason))) => Ok(Cell::text(reason.as_str())),
        (Some(Value::Number(_)), None | Some(Value::Null)) => Ok(Cell::Null),
        _ => Err(shape(format!("{name} value and reason"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_share_keeps_numerator_and_denominator() {
        let metric = json!({"key": "bounce_rate", "unit": "fraction", "value": 0.5,
            "numerator": 1, "denominator": 2, "estimate": true, "suppressed": false});
        let cells = metric_cells(&metric, None, None).expect("cells");
        assert_eq!(
            cells[2],
            Cell::Number(serde_json::Number::from_f64(0.5).unwrap())
        );
        assert_eq!(cells[3], Cell::Number(1.into()));
        assert_eq!(cells[4], Cell::Number(2.into()));
        assert_eq!(cells[5], Cell::Bool(true));
        assert_eq!(cells[6], Cell::Null);
    }

    #[test]
    fn a_null_keeps_its_reason_and_is_not_zero() {
        let metric = json!({"key": "conversion_rate", "unit": "fraction", "value": null,
            "reason": "no_visitor_identity", "estimate": true, "suppressed": false});
        let cells = metric_cells(&metric, None, None).expect("cells");
        assert_eq!(cells[2], Cell::Null);
        assert_eq!(cells[6], Cell::text("no_visitor_identity"));
    }

    #[test]
    fn a_point_takes_unit_and_estimate_from_its_series() {
        let series = json!({"metric": "visits", "unit": "count", "estimate": true});
        let point = json!({"start": "2026-11-11T00:00:00Z", "value": 3, "incomplete": false});
        let cells = metric_cells(&point, Some(&series), Some("visits")).expect("cells");
        assert_eq!(cells[0], Cell::text("visits"));
        assert_eq!(cells[1], Cell::text("count"));
        assert_eq!(cells[5], Cell::Bool(true));
    }

    #[test]
    fn a_value_with_a_reason_is_refused() {
        let metric = json!({"key": "visits", "unit": "count", "value": 1,
            "reason": "data_unavailable", "estimate": true});
        assert!(metric_cells(&metric, None, None).is_err());
    }
}
