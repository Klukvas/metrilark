//! The `PortfolioReport` object (OpenAPI) from planned and folded projects.

use super::numbers::{ProjectNumbers, totals};
use super::{PortfolioRequest, ProjectPlan, collection_status};
use crate::compare::CompareMode;
use crate::freshness::freshness_with_history;
use crate::gaps::data_gaps_json;
use crate::overview::period_incomplete;
use crate::routing::CURRENT_METRICS_V;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use chrono_tz::Tz;
use metrilark_ingestion::time::TimezoneHistory;
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The organization-wide part of the answer.
#[derive(Debug, Clone)]
pub struct PortfolioEnvelope {
    pub organization_id: String,
    pub environment: String,
    /// The worker's watermark (one for every project); none before its
    /// first checkpoint.
    pub processed_until: Option<DateTime<Utc>>,
    /// `max(ingest_outcome_flush.flushed_at)`.
    pub outcome_flushed_at: Option<DateTime<Utc>>,
}

/// One project, planned and folded, with what its row shows.
#[derive(Debug, Clone)]
pub struct PortfolioRow {
    pub project_id: String,
    pub name: String,
    pub domain: Option<String>,
    /// Canonical name of the project's zone (`resolve_report_timezone`).
    pub timezone: &'static str,
    pub zone: Tz,
    pub history: TimezoneHistory,
    /// `ingest_last` of the requested environment, latest of its sources.
    pub last_accepted_at: Option<DateTime<Utc>>,
    pub primary_goal_id: Option<String>,
    pub plan: ProjectPlan,
    pub numbers: ProjectNumbers,
}

fn instant(at: DateTime<Utc>) -> String {
    crate::clock::report_instant(at)
}

fn optional_instant(at: Option<DateTime<Utc>>) -> Value {
    at.map_or(Value::Null, |at| json!(instant(at)))
}

fn project_row(row: &PortfolioRow, envelope: &PortfolioEnvelope, now: DateTime<Utc>) -> Value {
    let status = collection_status(
        envelope.outcome_flushed_at,
        row.last_accepted_at,
        envelope.processed_until,
        now,
    );
    let mut out = json!({
        "project_id": row.project_id,
        "name": row.name,
        "domain": row.domain,
        "timezone": row.timezone,
        "collection": {
            "status": status,
            "last_accepted_at": optional_instant(row.last_accepted_at),
            "processed_until": optional_instant(envelope.processed_until),
        },
        "metrics": row.numbers.metrics(),
        "primary_goal_id": row.primary_goal_id,
        "data_gaps": data_gaps_json(&row.plan.gaps),
    });
    if let Some(until) = row.plan.comparison_until() {
        out["comparison_until"] = json!(instant(until));
    }
    out
}

/// Every day of the period is closed in every project's zone and none of
/// them is in «today» (`ReportEnvelope.freshness.is_complete`).
fn is_complete(
    rows: &[PortfolioRow],
    envelope: &PortfolioEnvelope,
    req: &PortfolioRequest,
) -> bool {
    let Some(processed_until) = envelope.processed_until else {
        return false;
    };
    rows.iter().all(|row| {
        freshness_with_history(
            processed_until,
            req.period,
            row.zone,
            req.now,
            Some(&row.history),
        )
        .is_complete
    })
}

/// `PortfolioReport` of the projects in `rows` (control plane order).
pub fn assemble_portfolio(
    req: &PortfolioRequest,
    envelope: &PortfolioEnvelope,
    rows: &[PortfolioRow],
) -> Value {
    let any_today = rows
        .iter()
        .any(|row| period_incomplete(req.period, row.zone, req.now));
    let numbers: Vec<ProjectNumbers> = rows.iter().map(|row| row.numbers.clone()).collect();
    let mut out = json!({
        "version": 1,
        "organization_id": envelope.organization_id,
        "environment": envelope.environment,
        "period": {
            "from": req.period.from.to_string(),
            "to": req.period.to.to_string(),
            "is_current_interval_incomplete": any_today,
        },
        "generated_at": instant(req.now),
        "freshness": {
            "processed_until": optional_instant(
                envelope.processed_until.filter(|_| !rows.is_empty())
            ),
            "is_complete": !any_today && is_complete(rows, envelope, req),
        },
        "metrics_v": CURRENT_METRICS_V,
        "projects": rows.iter().map(|row| project_row(row, envelope, req.now)).collect::<Vec<_>>(),
        "totals": { "metrics": totals(&numbers, req.compare) },
    });
    let legacy: BTreeSet<NaiveDate> = rows
        .iter()
        .flat_map(|row| row.plan.legacy_metrics_v_days.iter().copied())
        .collect();
    if !legacy.is_empty() {
        out["legacy_metrics_v_days"] =
            json!(legacy.iter().map(|d| d.to_string()).collect::<Vec<_>>());
    }
    if req.compare == CompareMode::PreviousPeriod {
        let days = Duration::days(req.period.day_count());
        out["comparison"] = json!({
            "from": (req.period.from - days).to_string(),
            "to": (req.period.from - Duration::days(1)).to_string(),
        });
    }
    out
}
