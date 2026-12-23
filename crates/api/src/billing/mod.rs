//! Billing operations of ticket 4-04: the catalog, the subscription, the
//! checkout and its status, plan changes. Reads never call the payment
//! provider (D-7b); the preview of a change does (OpenAPI 503).
pub mod change;
#[cfg(all(test, feature = "test-hooks"))]
mod change_tests;
pub mod checkout;
#[cfg(all(test, feature = "test-hooks"))]
mod checkout_tests;
#[cfg(all(test, feature = "test-hooks"))]
mod http_tests;
pub mod outbox;
#[cfg(all(test, feature = "test-hooks"))]
mod outbox_tests;
pub mod preview;
pub mod providers;
mod read;
pub mod reconcile;
#[cfg(all(test, feature = "test-hooks"))]
mod reconcile_tests;
pub mod routes;
pub mod timer;
#[cfg(all(test, feature = "test-hooks"))]
mod timer_tests;
pub mod views;
pub mod webhook;
#[cfg(all(test, feature = "test-hooks"))]
mod webhook_tests;

pub use providers::Providers;
pub use routes::BILLING_OPERATIONS;

use crate::{
    authz::{self, Scope},
    error::ApiError,
    http::{App, Session},
};
use axum::{http::StatusCode, response::Response};

pub fn is_operation(name: &str) -> bool {
    BILLING_OPERATIONS.iter().any(|op| op.name == name)
}

pub async fn run(
    app: &App,
    name: &str,
    session: &Session,
    path: &str,
    query: &str,
    body: &[u8],
    key: &checkout::KeyHeader,
) -> Result<Response, ApiError> {
    match name {
        checkout::OPERATION => return checkout::create(app, session, path, body, key).await,
        change::OPERATION => return change::change(app, session, path, body, key).await,
        preview::OPERATION => return preview::preview(app, session, path, query).await,
        _ => {}
    }
    let rule = authz::rule(name)?;
    if !rule.org_scoped() {
        return read::plans(app).await;
    }
    // Membership, state and role first: a foreign organization's checkout
    // id is never looked up.
    let (organization, _) = authz::admit(&app.tenancy, rule, session, Scope::parse(path)).await?;
    match name {
        "getSubscription" => read::subscription(app, organization).await,
        "getCheckout" => read::checkout(app, organization, path).await,
        _ => Err(ApiError::new(StatusCode::NOT_FOUND, "not_found")),
    }
}
