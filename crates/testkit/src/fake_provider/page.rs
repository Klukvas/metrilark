//! The checkout page behind `Checkout.url`: two buttons and nothing to type.
//! No card, name, address or any other field (4-04 «Деньги, провайдеры,
//! секреты — только fake»): the page cannot collect personal data.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

/// Nothing loads, nothing runs; the forms post back to this origin only.
const CSP: &str = "default-src 'none'; form-action 'self'; frame-ancestors 'none'";

/// Shown while the session is open. `checkout_ref` and `plan_id` passed the
/// provider-reference and plan-id patterns, so they need no escaping.
pub fn open(checkout_ref: &str, plan_id: &str) -> Response {
    let body = format!(
        concat!(
            "<!doctype html><html lang=\"ru\"><head><meta charset=\"utf-8\">",
            "<title>Тестовая оплата</title></head><body>",
            "<h1>Тестовая оплата</h1><p>Тариф: {plan_id}</p>",
            "<p>Тестовый провайдер: деньги не списываются.</p>",
            "<form method=\"post\" action=\"/checkout/{checkout_ref}/pay\">",
            "<button type=\"submit\">Оплатить</button></form>",
            "<form method=\"post\" action=\"/checkout/{checkout_ref}/decline\">",
            "<button type=\"submit\">Отклонить</button></form>",
            "</body></html>"
        ),
        checkout_ref = checkout_ref,
        plan_id = plan_id,
    );
    html(StatusCode::OK, body)
}

/// After a button, or for a session that is closed, expired or unknown.
pub fn message(status: StatusCode, text: &str) -> Response {
    let body = format!(
        concat!(
            "<!doctype html><html lang=\"ru\"><head><meta charset=\"utf-8\">",
            "<title>Тестовая оплата</title></head><body><p>{text}</p></body></html>"
        ),
        text = text,
    );
    html(status, body)
}

fn html(status: StatusCode, body: String) -> Response {
    let mut response = (status, body).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
