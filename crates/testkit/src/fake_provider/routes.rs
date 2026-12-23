//! HTTP surface of the process: the provider API the adapter calls, the
//! checkout page the payer opens, `/control/*` for tests and `/readyz` for
//! the stand that starts it (4-14 S7).

use super::delivery::Outbox;
use super::ledger::{Event, Ledger, Refusal};
use super::page;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use metrilark_billing::webhook::ProviderRef;
use serde::Deserialize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct AppState {
    ledger: Arc<Mutex<Ledger>>,
    outbox: Outbox,
}

impl AppState {
    pub fn new(outbox: Outbox) -> Self {
        Self {
            ledger: Arc::new(Mutex::new(Ledger::default())),
            outbox,
        }
    }

    fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs one change and queues its events under the ledger lock, so the
    /// webhook order is the order of the changes.
    fn apply(
        &self,
        change: impl FnOnce(&mut Ledger) -> Result<Vec<Event>, Refusal>,
    ) -> Result<(), Refusal> {
        let mut ledger = self.ledger();
        let events = change(&mut ledger)?;
        self.outbox.enqueue(events);
        Ok(())
    }
}

pub fn router(state: AppState) -> Router {
    let provider_api = Router::new()
        .route("/checkouts", post(create_checkout))
        .route("/checkouts/{checkout_ref}", get(checkout))
        .route("/checkouts/{checkout_ref}/revoke", post(revoke_checkout))
        .route("/subscriptions/{subscription_ref}", get(subscription))
        .route(
            "/subscriptions/{subscription_ref}/{action}",
            post(subscription_action),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            unless_unavailable,
        ));
    Router::new()
        .merge(provider_api)
        .route("/checkout/{checkout_ref}", get(checkout_page))
        .route("/checkout/{checkout_ref}/pay", post(pay))
        .route("/checkout/{checkout_ref}/decline", post(decline))
        .route("/control/delay", post(control_delay))
        .route("/control/repeat", post(control_repeat))
        .route("/control/drop", post(control_drop))
        .route("/control/reorder", post(control_reorder))
        .route("/control/unavailable", post(control_unavailable))
        // Outside the provider API: `/control/unavailable` simulates the
        // provider being down, not this process, so readiness stays 200.
        .route("/readyz", get(ready))
        .with_state(state)
}

/// Ready once it listens: the fake has no dependency to wait for.
async fn ready() -> StatusCode {
    StatusCode::OK
}

/// The provider clock, in whole seconds: webhooks and `GET` show the same
/// instants.
fn now() -> DateTime<Utc> {
    let now = Utc::now();
    DateTime::from_timestamp(now.timestamp(), 0).unwrap_or(now)
}

fn refusal(refusal: Refusal) -> Response {
    let status = match refusal {
        Refusal::Unknown => StatusCode::NOT_FOUND,
        Refusal::Conflict => StatusCode::CONFLICT,
        Refusal::Invalid => StatusCode::UNPROCESSABLE_ENTITY,
    };
    status.into_response()
}

/// A path segment is a provider reference or the route does not exist.
fn reference(raw: String) -> Option<String> {
    ProviderRef::try_from(raw)
        .ok()
        .map(|valid| valid.as_str().to_owned())
}

async fn unless_unavailable(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if state.outbox.is_unavailable() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    next.run(request).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewCheckout {
    checkout_id: Uuid,
    plan_id: String,
}

async fn create_checkout(State(state): State<AppState>, Json(body): Json<NewCheckout>) -> Response {
    let created = state
        .ledger()
        .create_checkout(body.checkout_id, &body.plan_id, now());
    match created {
        Ok(created) => (StatusCode::CREATED, Json(created)).into_response(),
        Err(refused) => refusal(refused),
    }
}

async fn revoke_checkout(
    State(state): State<AppState>,
    Path(checkout_ref): Path<String>,
) -> Response {
    let Some(checkout_ref) = reference(checkout_ref) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match state.ledger().revoke_checkout(&checkout_ref) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(refused) => refusal(refused),
    }
}

async fn checkout(State(state): State<AppState>, Path(checkout_ref): Path<String>) -> Response {
    match state.ledger().checkout(&checkout_ref, now()) {
        Some(view) => Json(view).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn subscription(
    State(state): State<AppState>,
    Path(subscription_ref): Path<String>,
) -> Response {
    match state.ledger().subscription(&subscription_ref) {
        Some(view) => Json(view.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanChange {
    plan_id: String,
    effective_at: Option<DateTime<Utc>>,
}

async fn subscription_action(
    State(state): State<AppState>,
    Path((subscription_ref, action)): Path<(String, String)>,
    body: Option<Json<PlanChange>>,
) -> Response {
    let Some(subscription_ref) = reference(subscription_ref) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let at = now();
    let outcome = state.apply(|ledger| match (action.as_str(), body) {
        ("change", Some(Json(change))) => {
            ledger.change_plan(&subscription_ref, &change.plan_id, change.effective_at, at)
        }
        ("change", None) => Err(Refusal::Invalid),
        ("cancel_at_period_end", None) => ledger.cancel_at_period_end(&subscription_ref, at),
        ("cancel_now", None) => ledger.cancel_now(&subscription_ref, at),
        ("resume", None) => ledger.resume(&subscription_ref, at),
        ("cancel_at_period_end" | "cancel_now" | "resume", Some(_)) => Err(Refusal::Invalid),
        _ => Err(Refusal::Unknown),
    });
    match outcome {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(refused) => refusal(refused),
    }
}

async fn checkout_page(
    State(state): State<AppState>,
    Path(checkout_ref): Path<String>,
) -> Response {
    let ledger = state.ledger();
    match ledger.open_session_plan(&checkout_ref, now()) {
        Some(plan_id) => page::open(&checkout_ref, plan_id),
        None => page::message(
            StatusCode::NOT_FOUND,
            "Сессия оплаты закрыта или не найдена.",
        ),
    }
}

async fn pay(State(state): State<AppState>, Path(checkout_ref): Path<String>) -> Response {
    let paid = state.apply(|ledger| ledger.pay(&checkout_ref, now()));
    finish(paid, "Оплата принята. Окно можно закрыть.")
}

async fn decline(State(state): State<AppState>, Path(checkout_ref): Path<String>) -> Response {
    let declined = state.apply(|ledger| ledger.decline(&checkout_ref, now()));
    finish(declined, "Оплата отклонена. Окно можно закрыть.")
}

fn finish(outcome: Result<(), Refusal>, done: &str) -> Response {
    match outcome {
        Ok(()) => page::message(StatusCode::OK, done),
        Err(Refusal::Unknown) => page::message(StatusCode::NOT_FOUND, "Сессия оплаты не найдена."),
        Err(Refusal::Conflict | Refusal::Invalid) => {
            page::message(StatusCode::CONFLICT, "Сессия оплаты уже закрыта.")
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delay {
    ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Repeat {
    times: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DropCount {
    count: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Switch {
    enabled: bool,
}

fn applied(result: Result<(), super::delivery::OutOfRange>) -> StatusCode {
    match result {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::UNPROCESSABLE_ENTITY,
    }
}

async fn control_delay(State(state): State<AppState>, Json(body): Json<Delay>) -> StatusCode {
    applied(state.outbox.set_delay(body.ms))
}

async fn control_repeat(State(state): State<AppState>, Json(body): Json<Repeat>) -> StatusCode {
    applied(state.outbox.set_repeat(body.times))
}

async fn control_drop(State(state): State<AppState>, Json(body): Json<DropCount>) -> StatusCode {
    state.outbox.set_drop(body.count);
    StatusCode::NO_CONTENT
}

async fn control_reorder(State(state): State<AppState>, Json(body): Json<Switch>) -> StatusCode {
    state.outbox.set_reorder(body.enabled);
    StatusCode::NO_CONTENT
}

async fn control_unavailable(
    State(state): State<AppState>,
    Json(body): Json<Switch>,
) -> StatusCode {
    state.outbox.set_unavailable(body.enabled);
    StatusCode::NO_CONTENT
}
