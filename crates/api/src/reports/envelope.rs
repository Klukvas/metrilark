//! The envelope every project report answers in: scope, period,
//! freshness, `metrics_v`, data gaps, data and the block errors.

use crate::dto;
use chrono::NaiveDate;
use metrilark_query::{CURRENT_METRICS_V, data_gaps_json, report_instant};
use serde_json::{Value, json};

#[allow(clippy::too_many_arguments)]
pub(super) fn base_envelope(
    org: uuid::Uuid,
    project: uuid::Uuid,
    environment: &str,
    req: &metrilark_query::ReportRequest,
    fresh: metrilark_query::Freshness,
    legacy: &[NaiveDate],
    gaps: &[metrilark_query::DataGap],
    data: Value,
    errors: Option<Value>,
) -> Value {
    let mut envelope = json!({
        "version": 1,
        "scope": {
            "organization_id": dto::typeid("org", org),
            "project_id": dto::typeid("prj", project),
            "environment": environment,
        },
        "period": {
            "from": req.period.from.to_string(),
            "to": req.period.to.to_string(),
            "timezone": req.report_timezone,
            "is_current_interval_incomplete": fresh.current_interval_incomplete,
        },
        "generated_at": report_instant(req.now),
        "freshness": {
            "processed_until": report_instant(fresh.processed_until),
            "is_complete": fresh.is_complete,
        },
        "metrics_v": CURRENT_METRICS_V,
        "data_gaps": data_gaps_json(gaps),
        "data": data,
    });
    if !legacy.is_empty() {
        envelope["legacy_metrics_v_days"] =
            json!(legacy.iter().map(|d| d.to_string()).collect::<Vec<_>>());
    }
    if let Some(errors) = errors {
        envelope["errors"] = errors;
    }
    envelope
}
