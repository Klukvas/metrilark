//! Correlation covers every response origin without touching successful bodies.
use super::{super::*, support::*};
use crate::{SourceClass, journal::WriteOutput, retry::FixedJitter};
use axum::{
    body::Body,
    http::{HeaderValue, Request},
};
use serde_json::{Value, json};
use std::time::Duration;
use tower::ServiceExt;

const REQUEST_ID: &str = "AABBCCDD-0123-4567-89AB-0123456789AB";

#[derive(Clone, Copy, Debug)]
enum HeaderState {
    Absent,
    Valid,
    Invalid,
    Repeated,
}
const HEADERS: [HeaderState; 4] = [
    HeaderState::Absent,
    HeaderState::Valid,
    HeaderState::Invalid,
    HeaderState::Repeated,
];
fn header(mut request: Request<Body>, state: HeaderState) -> Request<Body> {
    let headers = request.headers_mut();
    match state {
        HeaderState::Absent => {}
        HeaderState::Valid => {
            headers.insert("x-request-id", HeaderValue::from_static(REQUEST_ID));
        }
        HeaderState::Invalid => {
            headers.insert("x-request-id", HeaderValue::from_static("private-marker"));
        }
        HeaderState::Repeated => {
            headers.append("x-request-id", HeaderValue::from_static(REQUEST_ID));
            headers.append("x-request-id", HeaderValue::from_static(REQUEST_ID));
        }
    }
    request
}
fn config() -> HttpConfig {
    HttpConfig {
        retry_jitter: Arc::new(FixedJitter::Center),
        ..HttpConfig::default()
    }
}
fn protected<W: JournalWriter + 'static>(writer: Arc<W>, config: HttpConfig) -> Router {
    let control = Arc::new(fake::FakeControlPlane::new(
        now(),
        Lookup::Resolved(resolved(SourceClass::PublicBrowser)),
    ));
    ingest_router_with_config(writer, control, ring(), config).expect("router")
}
struct Hung;
impl JournalWriter for Hung {
    async fn write(&self, _: WriteInput) -> Result<WriteOutput, crate::journal::WriteError> {
        std::future::pending().await
    }
}

#[derive(Clone, Copy, Debug)]
enum ErrorPath {
    Handler,
    Fallback,
    Shed,
    Timeout,
}
impl ErrorPath {
    fn app(self) -> Router {
        match self {
            Self::Shed => protected(
                Arc::new(Writer::new()),
                HttpConfig {
                    max_in_flight: 0,
                    ..config()
                },
            ),
            Self::Timeout => protected(
                Arc::new(Hung),
                HttpConfig {
                    request_timeout: Duration::from_secs(1),
                    ..config()
                },
            ),
            _ => protected(Arc::new(Writer::new()), config()),
        }
    }
    fn request(self) -> Request<Body> {
        match self {
            Self::Handler => request(SourceClass::PublicBrowser, "{"),
            Self::Fallback => Request::builder()
                .uri("/missing")
                .body(Body::empty())
                .expect("request"),
            _ => request(SourceClass::PublicBrowser, event().to_string()),
        }
    }
    fn status(self) -> u16 {
        match self {
            Self::Handler => 400,
            Self::Fallback => 404,
            _ => 503,
        }
    }
}

#[tokio::test(start_paused = true)]
async fn every_error_origin_uses_exactly_one_valid_header_and_preserves_the_response() {
    for path in [
        ErrorPath::Handler,
        ErrorPath::Fallback,
        ErrorPath::Shed,
        ErrorPath::Timeout,
    ] {
        let app = path.app();
        let baseline = call_raw(&app, path.request()).await;
        assert_eq!(baseline.0, path.status(), "{path:?}");
        for state in HEADERS {
            let (status, headers, body) = call_raw(&app, header(path.request(), state)).await;
            let mut expected: Value = serde_json::from_slice(&baseline.2).expect("JSON");
            if matches!(state, HeaderState::Valid) {
                expected["request_id"] = json!(REQUEST_ID);
            }
            assert_eq!(status, baseline.0, "{path:?} {state:?}");
            assert_eq!(body, serde_json::to_vec(&expected).expect("JSON"));
            let mut expected_headers = baseline.1.clone();
            for (name, value) in &mut expected_headers {
                if name == "content-length" {
                    *value = body.len().to_string().into_bytes();
                }
            }
            assert_eq!(headers, expected_headers, "{path:?} {state:?}");
        }
    }
}

#[tokio::test]
async fn accepted_duplicate_and_mixed_batch_successes_are_byte_for_byte_unchanged() {
    let batch = json!({"batch_id": ID, "events": [event(), {"name": "invalid"}]});
    for payload in [event(), batch] {
        let baseline = Harness::new(SourceClass::PublicBrowser);
        let first = call_raw(
            &baseline.router,
            request(SourceClass::PublicBrowser, payload.to_string()),
        )
        .await;
        let duplicate = call_raw(
            &baseline.router,
            request(SourceClass::PublicBrowser, payload.to_string()),
        )
        .await;
        assert_eq!(first.0, 202);
        assert_eq!(duplicate.0, 202);
        for state in HEADERS {
            let h = Harness::new(SourceClass::PublicBrowser);
            for expected in [&first, &duplicate] {
                let actual = call_raw(
                    &h.router,
                    header(
                        request(SourceClass::PublicBrowser, payload.to_string()),
                        state,
                    ),
                )
                .await;
                assert_eq!(&actual, expected, "{state:?}");
            }
        }
    }
}

#[tokio::test]
async fn uuid_spelling_is_preserved_and_other_shapes_and_obs_text_are_omitted() {
    let h = Harness::new(SourceClass::PublicBrowser);
    for (raw, valid) in [
        (REQUEST_ID.as_bytes(), true),
        (b"00000000-0000-0000-0000-000000000000", true),
        (b"aabbccdd-0123-4567-89ab-0123456789ab", true),
        (b"aabbccdd0123456789ab0123456789ab", false),
        (b"{aabbccdd-0123-4567-89ab-0123456789ab}", false),
        (b"aabbccdd-0123-4567-89ab-0123456789az", false),
        (b"\xff", false),
    ] {
        let mut req = request(SourceClass::PublicBrowser, "{");
        req.headers_mut().insert(
            "x-request-id",
            HeaderValue::from_bytes(raw).expect("header"),
        );
        let (_, _, body) = call(&h.router, req).await;
        assert_eq!(
            body.get("request_id").and_then(Value::as_str),
            valid.then(|| std::str::from_utf8(raw).expect("UUID"))
        );
    }
}

#[tokio::test]
async fn an_inner_direct_request_cannot_inherit_an_outer_requests_id() {
    let app = Harness::new(SourceClass::PublicBrowser).router;
    // The outer request has an id; the nested direct request does not.
    let outer = Router::new()
        .fallback(move || {
            let app = app.clone();
            async move {
                app.oneshot(request(SourceClass::PublicBrowser, "{"))
                    .await
                    .expect("response")
            }
        })
        .layer(axum::middleware::from_fn(super::super::request_id::include));
    let (_, _, body) = call(
        &outer,
        header(ErrorPath::Fallback.request(), HeaderState::Valid),
    )
    .await;
    assert!(body.get("request_id").is_none());
}
