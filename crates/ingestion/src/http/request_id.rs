//! Caddy owns request-id generation. The outer layer correlates only our error
//! renderer's JSON values; it never reads or reparses a response body.
use axum::{
    Json,
    extract::Request,
    http::{HeaderMap, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::Value;

#[derive(Clone)]
pub(super) struct ErrorBody(pub Value);

pub(super) async fn include(request: Request, next: Next) -> Response {
    let id = validated(request.headers()).map(str::to_owned);
    let mut response = next.run(request).await;
    let error = response.extensions_mut().remove::<ErrorBody>();
    if let (Some(id), Some(ErrorBody(mut value))) = (id, error) {
        value["request_id"] = Value::String(id);
        let (parts, body) = Json(value).into_response().into_parts();
        // Keep status, retry/cache headers and extensions from the original
        // response. Only the body length changes with the correlation field.
        response.headers_mut().remove(header::CONTENT_LENGTH);
        if let Some(length) = parts.headers.get(header::CONTENT_LENGTH) {
            response
                .headers_mut()
                .insert(header::CONTENT_LENGTH, length.clone());
        }
        *response.body_mut() = body;
    }
    response
}

/// Match `metrilark_server::request_id`: repeated headers are ambiguous, even
/// when their values agree; no direct-path replacement is generated here.
fn validated(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all("x-request-id").iter();
    let id = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    // `Uuid::try_parse` also permits simple/braced/URN forms. The 36-byte
    // bound selects the hyphenated hex shape used by telemetry's uuid(false).
    Some(id).filter(|id| id.len() == 36 && uuid::Uuid::try_parse(id).is_ok())
}
