//! OpenAPI `Plan`, `Subscription`, `Checkout` (4-04 S7) and
//! `PlanChangePreview` (S9) bodies. One
//! subscription function serves `getSubscription`, `keepOrganizationData` and
//! the billing block of `getUsage`, so the three screens never disagree.
use crate::dto::typeid;
use chrono::Duration;
use metrilark_billing::dates::{RETENTION_GRACE, auto_deletion_at};
use metrilark_billing::preview::{PeriodUnit, RetentionTerms};
use metrilark_metering::usage_screen::{PlanTerms, UsagePlan};
use metrilark_storage::billing::{CatalogEntry, CheckoutView, PlanChangePreview, Price};
use metrilark_storage::tenancy::KeptData;
use serde_json::{Value, json};

/// Trial lasts 30 days from its start; it can start within 30 days of creation.
const TRIAL_DAYS: i64 = 30;
/// Billing period of every paid tier (`Plan.interval`).
const PAID_INTERVAL: &str = "month";

/// OpenAPI `Plan`: points in events, the same units as `Usage.plan`.
pub fn plan(entry: &CatalogEntry) -> Value {
    let points = UsagePlan::from_terms(PlanTerms {
        plan_id: entry.id.clone(),
        name: entry.name.clone(),
        included_events: entry.included_events,
        stop_point_pct: entry.stop_point_pct,
        trusted_stop_pct: entry.trusted_stop_pct,
        tolerance: entry.tolerance,
        staging_limit: entry.staging_limit,
    });
    let mut body = json!({
        "id": points.id, "name": points.name,
        "included_events": points.included_events,
        "stop_point_events": points.stop_point_events,
        "tolerance_events": points.tolerance_events,
        "trusted_stop_point_events": points.trusted_stop_point_events,
        "staging_limit_events": points.staging_limit_events,
        "overage": "none", "self_serve": entry.self_serve,
        "price": entry.price.as_ref().map(money),
    });
    if entry.id != "trial" {
        body["interval"] = json!(PAID_INTERVAL);
    }
    body
}

fn money(price: &Price) -> Value {
    json!({ "amount_minor": price.amount_minor, "currency": price.currency })
}

/// OpenAPI `Subscription` from `organization_billing_state` (2-35) and the
/// provider rows (4-04). State and ingestion labels are the view's, compared
/// at the database clock that computed them; a live `pending` checkout is
/// shown as `pending` of its plan without touching those labels (D-7b).
pub fn subscription(kept: &KeptData) -> Value {
    let billing = &kept.billing;
    let provider = &kept.provider;
    let now = kept.server_now;
    let ingest_allowed = billing.ingest_allowed_from.is_some_and(|from| from <= now)
        && billing.ingest_stops_at.is_none_or(|stops| now < stops);
    let (state, plan_id) = match &provider.live_checkout_plan_id {
        Some(plan) => ("pending", Some(plan.clone())),
        None => (billing.billing_state.as_str(), stored_plan(kept)),
    };
    let paying = state == "active" && !billing.cancel_at_period_end;
    let scheduled_plan_id = provider
        .scheduled_plan_id
        .clone()
        .filter(|scheduled| paying && Some(scheduled) != plan_id.as_ref());
    // Counted from the moment the organization lost its right to ingest; while
    // it has one (trial or an active subscription) nothing is scheduled.
    let auto_deletion = if ingest_allowed {
        None
    } else {
        auto_deletion_at(
            billing.unpaid_since,
            kept.data_kept_at,
            kept.autodelete_warned_at,
        )
    };
    // Only a paid subscription had paid retention to reduce (ADR-0008 п. 1).
    let had_paid_retention = matches!(
        billing.billing_state.as_str(),
        "active" | "past_due" | "canceled"
    );
    let retention_reduces_at = billing
        .unpaid_since
        .filter(|_| had_paid_retention)
        .map(|unpaid| unpaid + RETENTION_GRACE);
    json!({
        "state": state, "plan_id": plan_id,
        "trial_started_at": kept.trial_started_at,
        "trial_ends_at": kept.trial_started_at.map(|at| at + Duration::days(TRIAL_DAYS)),
        "trial_available": billing.trial_available, "past_due_since": billing.past_due_since,
        "current_period_end": billing.current_period_end, "canceled_at": billing.canceled_at,
        "next_payment_at": billing.current_period_end.filter(|_| paying),
        "price": provider.price.as_ref().map(money),
        "cancel_at_period_end": billing.cancel_at_period_end,
        "scheduled_plan_id": scheduled_plan_id,
        "ingest_allowed": ingest_allowed, "ingest_stops_at": billing.ingest_stops_at,
        "unpaid_since": billing.unpaid_since, "data_kept_at": kept.data_kept_at,
        "auto_deletion_at": auto_deletion, "retention_reduces_at": retention_reduces_at,
    })
}

/// The provider subscription's plan; without one, the plan the state implies.
fn stored_plan(kept: &KeptData) -> Option<String> {
    kept.provider.subscription_plan_id.clone().or_else(|| {
        match kept.billing.billing_state.as_str() {
            "trialing" => Some("trial".to_owned()),
            "internal" => Some("internal".to_owned()),
            _ => None,
        }
    })
}

/// OpenAPI `Checkout`. A `pending` row past `expires_at` is already
/// `expired`: the expiry timer only catches up with what the reader sees.
pub fn checkout(stored: &CheckoutView) -> Value {
    let expired = stored.state == "pending" && stored.expires_at <= stored.server_now;
    let state = if expired {
        "expired"
    } else {
        stored.state.as_str()
    };
    let url = stored.url.as_deref().filter(|_| state == "pending");
    let error_code = stored.error_code.as_deref().filter(|_| state == "failed");
    json!({
        "id": typeid("chk", stored.id), "state": state, "url": url,
        "plan_id": stored.plan_id, "created_at": stored.created_at,
        "error_code": error_code,
    })
}

/// OpenAPI `PlanChangePreview`; `plan_id` is echoed as the client sent it.
pub fn plan_change_preview(plan_id: &str, change: &PlanChangePreview) -> Value {
    let preview = &change.preview;
    json!({
        "plan_id": plan_id, "kind": preview.kind.preview_kind(),
        "effective_at": preview.effective_at,
        "price": change.price.as_ref().map(money),
        "consequences": preview.consequences,
        "retention": {
            "current": retention(&preview.retention_current),
            "after": retention(&preview.retention_after),
            "changes_at": preview.retention_changes_at,
        },
    })
}

fn retention(terms: &RetentionTerms) -> Value {
    let period =
        |(value, unit): (u32, PeriodUnit)| json!({ "value": value, "unit": unit.as_str() });
    json!({ "kind": terms.kind, "aggregates": period(terms.aggregates), "raw": period(terms.raw) })
}

#[cfg(test)]
#[path = "views_tests.rs"]
mod tests;
