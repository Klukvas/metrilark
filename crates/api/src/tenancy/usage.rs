//! `getUsage` — the usage screen (ticket 3-11; ADR-0004 п. 11, metering.md
//! «Экран потребления»). Rows come from one control-plane snapshot; the
//! screen is assembled by `metrilark_metering::usage_screen`, and the billing
//! block is the one `getSubscription` computes.
use super::Scoped;
use crate::{billing, dto::typeid, error::ApiError};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_metering::usage_screen::{
    ProjectUsage, UsageCounts, UsagePlan, UsageScreen, UsageScreenError, UsageWindow, assemble,
};
use serde_json::{Value, json};

/// Fields of `Subscription` that `Usage.subscription` shows a viewer; prices
/// and payment dates stay in the owner's `getSubscription`.
const SUBSCRIPTION_FIELDS: [&str; 5] = [
    "state",
    "ingest_allowed",
    "past_due_since",
    "ingest_stops_at",
    "auto_deletion_at",
];

pub async fn get(request: &Scoped<'_>) -> Result<Response, ApiError> {
    let snapshot = request.app.tenancy.usage(request.organization).await?;
    let screen = assemble(snapshot.inputs).map_err(refused)?;
    let subscription = viewer_subscription(&billing::views::subscription(&snapshot.kept));
    Ok(Json(usage(&screen, subscription)).into_response())
}

/// A broken invariant (more than 200 rows, a mirror row without a project, an
/// unknown flag) is answered with 500 and never with a partial screen
/// (консилиум 3-15 / S3-04).
/// The organization is not logged: `organization_id` is outside the
/// telemetry allowlist (privacy.md) and would only print as redacted; the
/// request id of the span ties the event to the request.
fn refused(error: UsageScreenError) -> ApiError {
    tracing::error!(
        target: "metrilark_api::usage",
        code = "usage_screen_invariant_broken",
        reason = %error,
        "usage screen invariant broken; screen refused"
    );
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
}

fn viewer_subscription(full: &Value) -> Value {
    SUBSCRIPTION_FIELDS
        .iter()
        .map(|field| ((*field).to_owned(), full[*field].clone()))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn usage(screen: &UsageScreen, subscription: Value) -> Value {
    json!({
        "window": screen.window.as_ref().map(window),
        "plan": screen.plan.as_ref().map(plan),
        "counts": counts(&screen.counts),
        "credits": screen.credits,
        "by_project": screen.by_project.iter().map(project).collect::<Vec<_>>(),
        "stop_state": {
            "stopped": screen.stop_state.stopped,
            "trusted_stopped": screen.stop_state.trusted_stopped,
            "staging_stopped": screen.stop_state.staging_stopped,
        },
        "updated_at": screen.freshness.updated_at,
        "stale": screen.freshness.stale,
        "subscription": subscription,
        "sealed": { "until": screen.sealed.until, "billable": screen.sealed.billable },
    })
}

fn window(window: &UsageWindow) -> Value {
    json!({ "kind": window.kind.as_str(), "start": window.start, "end": window.end })
}

/// There is no overage charge past the stop point: intake stops (ADR-0004 п. 2).
fn plan(plan: &UsagePlan) -> Value {
    json!({
        "id": plan.id,
        "name": plan.name,
        "included_events": plan.included_events,
        "stop_point_events": plan.stop_point_events,
        "tolerance_events": plan.tolerance_events,
        "trusted_stop_point_events": plan.trusted_stop_point_events,
        "staging_limit_events": plan.staging_limit_events,
        "overage": "none",
    })
}

fn project(project: &ProjectUsage) -> Value {
    json!({
        "project_id": typeid("prj", project.project_id),
        "name": project.name,
        "deleted": project.deleted,
        "counts": counts(&project.counts),
    })
}

fn counts(counts: &UsageCounts) -> Value {
    json!({
        "accepted": counts.accepted,
        "billable": counts.billable,
        "trusted_billable": counts.trusted_billable,
        "bot": counts.bot,
        "staging": counts.staging,
        "diagnostic": counts.diagnostic,
    })
}
