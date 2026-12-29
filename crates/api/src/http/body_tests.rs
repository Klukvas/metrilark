//! Transport tests run through the registered routes before auth/field validation.
use super::*;
use axum::body::{Bytes, to_bytes};
use http_body::{Frame, SizeHint};
use std::{
    collections::VecDeque,
    pin::Pin,
    task::{Context, Poll},
};
use tower::ServiceExt;

type FrameResult = Result<Frame<Bytes>, std::io::Error>;
struct Chunks(VecDeque<FrameResult>);
impl axum::body::HttpBody for Chunks {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<FrameResult>> {
        Poll::Ready(self.0.pop_front())
    }
    fn size_hint(&self) -> SizeHint {
        SizeHint::default()
    }
}
fn chunked(bytes: Vec<u8>) -> Body {
    let frames = bytes
        .chunks(1024)
        .map(|chunk| Ok(Frame::data(Bytes::copy_from_slice(chunk))))
        .collect();
    Body::new(Chunks(frames))
}
#[derive(Debug)]
struct UnusedCopy;
impl metrilark_storage::lifecycle_copy::LifecycleCopy for UnusedCopy {
    fn put<'a>(
        &'a self,
        _: &'a str,
        _: Vec<u8>,
    ) -> metrilark_storage::lifecycle_copy::PutFuture<'a> {
        panic!("transport checks must not write lifecycle copies")
    }
}
fn app() -> App {
    use metrilark_core::config::PostgresSettings;
    use metrilark_identity::PasswordPepper;
    let auth = PgAuth::new(&PostgresSettings {
        host: "127.0.0.1".into(),
        port: 1,
        user: "cp_api".into(),
        database: "unused".into(),
        max_connections: 1,
        acquire_timeout_ms: 50,
        password: Some("fixture-only-unused-trust-password".into()),
        password_file: None,
    })
    .expect("lazy fixture");
    let keys = Arc::new(
        SessionKeys::new(
            1,
            "fixture-master-key-32-characters-minimum".into(),
            None,
            "fixture-suppression-key-32-characters".into(),
        )
        .expect("transport fixture"),
    );
    App {
        tenancy: auth.tenancy(keys.clone()),
        auth,
        keys,
        plan: Arc::new(metrilark_control::plan::StubPlan),
        copy: Arc::new(UnusedCopy),
        passwords: PasswordEngine::new(
            PasswordPepper {
                kid: 1,
                secret: "fixture-pepper-key-32-characters-minimum".into(),
            },
            vec![],
        )
        .expect("transport fixture"),
        rates: Arc::new(AuthRateLimiter::new().expect("transport fixture")),
        login_failures: Arc::new(crate::passwords::failures::FailureWrites::new()),
        recovery_writes: Arc::new(crate::passwords::failures::FailureWrites::recovery()),
        registration_writes: Arc::new(crate::passwords::failures::FailureWrites::registration()),
        devices: Arc::new(DeviceLabels::new().expect("transport fixture")),
        google: None,
        origin: "https://example.test".into(),
        trusted_proxies: vec![],
        query_ch: None,
        checkpoint_stream: "main".into(),
        report_queue: std::sync::Arc::new(crate::reports::ReportQueue::new()),
        downloads: crate::exports::download::Downloads::unused(),
        billing: Default::default(),
    }
}
fn body_operations() -> Vec<&'static Operation> {
    let contract = include_str!("../../../../docs/contracts/api.openapi.yaml");
    let mut name = "";
    let mut bodies = std::collections::BTreeSet::new();
    for line in contract.lines() {
        if let Some(value) = line.strip_prefix("      operationId: ") {
            name = value;
        }
        if line == "      requestBody:" {
            bodies.insert(name);
        }
    }
    all_operations()
        .filter(|op| bodies.contains(op.name))
        .collect()
}
fn request(op: &Operation, body: Body, length: Option<usize>) -> Request {
    let mut builder = Request::builder()
        .method(op.verb)
        .uri(op.path)
        .header("origin", "https://example.test")
        .header("content-type", "application/json")
        .header("x-request-id", "019a0000-0000-7000-8000-000000000016");
    if let Some(length) = length {
        builder = builder.header("content-length", length);
    } else {
        builder = builder.header("transfer-encoding", "chunked");
    }
    builder.body(body).expect("transport fixture")
}
#[tokio::test]
async fn every_registered_body_operation_enforces_declared_and_chunked_budgets() {
    let (router, _) = router(app());
    let operations = body_operations();
    assert!(
        operations
            .iter()
            .any(|op| op.name == "updateProjectSettings")
    );
    assert!(operations.iter().any(|op| op.name == "confirmRegistration"));
    for op in operations {
        let limit = operations::body_limit(op.name);
        for declared in [true, false] {
            let response = router
                .clone()
                .oneshot(request(
                    op,
                    chunked(vec![b'x'; limit + 1]),
                    declared.then_some(limit + 1),
                ))
                .await
                .expect("transport fixture");
            assert_eq!(
                response.status(),
                StatusCode::PAYLOAD_TOO_LARGE,
                "{} declared={declared}",
                op.name
            );
            let body: serde_json::Value = serde_json::from_slice(
                &to_bytes(response.into_body(), 4096)
                    .await
                    .expect("transport fixture"),
            )
            .expect("transport fixture");
            assert_eq!(body["code"], "payload_too_large");
            assert_eq!(body["request_id"], "019a0000-0000-7000-8000-000000000016");
            assert!(body.get("details").is_none());
            // Valid JSON padded to exactly the byte boundary reaches auth or field validation.
            let mut exact = vec![b' '; limit];
            exact[..2].copy_from_slice(b"{}");
            let response = router
                .clone()
                .oneshot(request(
                    op,
                    chunked(exact.clone()),
                    declared.then_some(limit),
                ))
                .await
                .expect("transport fixture");
            assert_ne!(
                response.status(),
                StatusCode::PAYLOAD_TOO_LARGE,
                "{} exact boundary",
                op.name
            );
            assert_ne!(
                response.status(),
                StatusCode::BAD_REQUEST,
                "{} exact JSON",
                op.name
            );
            assert_eq!(
                operations::read_body(
                    chunked(exact),
                    limit,
                    declared.then_some(limit as u64),
                    None
                )
                .await
                .expect("transport fixture")
                .len(),
                limit
            );
        }
    }
}
struct Unread;
impl axum::body::HttpBody for Unread {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<FrameResult>> {
        panic!("early rejection must not poll body")
    }
}
#[tokio::test]
async fn origin_precedes_declared_length_and_length_rejection_never_reads_body() {
    let (router, _) = router(app());
    let op = body_operations()
        .into_iter()
        .find(|op| op.name == "login")
        .expect("transport fixture");
    let mut invalid = request(op, Body::new(Unread), Some(16_385));
    invalid
        .headers_mut()
        .insert("origin", HeaderValue::from_static("https://other.test"));
    assert_eq!(
        router
            .clone()
            .oneshot(invalid)
            .await
            .expect("transport fixture")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        router
            .oneshot(request(op, Body::new(Unread), Some(16_385)))
            .await
            .expect("transport fixture")
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}
#[tokio::test]
async fn interrupted_body_is_invalid_payload_and_io_timeout_is_408() {
    let (router, _) = router(app());
    let op = body_operations()
        .into_iter()
        .find(|op| op.name == "login")
        .expect("transport fixture");
    for (kind, status, code) in [
        (
            std::io::ErrorKind::ConnectionReset,
            StatusCode::BAD_REQUEST,
            "invalid_payload",
        ),
        (
            std::io::ErrorKind::TimedOut,
            StatusCode::REQUEST_TIMEOUT,
            "request_timeout",
        ),
    ] {
        let frames = VecDeque::from([
            Ok(Frame::data(Bytes::from_static(b"{"))),
            Err(std::io::Error::new(kind, "fixture-private-input")),
        ]);
        let response = router
            .clone()
            .oneshot(request(op, Body::new(Chunks(frames)), None))
            .await
            .expect("transport fixture");
        assert_eq!(response.status(), status);
        let body: serde_json::Value = serde_json::from_slice(
            &to_bytes(response.into_body(), 4096)
                .await
                .expect("transport fixture"),
        )
        .expect("transport fixture");
        assert_eq!(body["code"], code);
        assert!(body.get("details").is_none());
        assert!(!body.to_string().contains("fixture-private-input"));
    }
}

#[tokio::test]
async fn oversized_body_logs_only_code_request_id_and_numeric_declared_size() {
    // Tracing callsite interest is process-global. Keep capture independent of
    // parallel tests that exercise the same callsite without a subscriber.
    if std::env::var_os("METRILARK_BODY_LOG_TEST_CHILD").is_none() {
        let result = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", "http::body_tests::oversized_body_logs_only_code_request_id_and_numeric_declared_size", "--nocapture"])
            .env("METRILARK_BODY_LOG_TEST_CHILD", "1")
            .output().expect("isolated log test");
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    use std::io::Write;
    #[derive(Clone, Default)]
    struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("logs").extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (router, _) = router(app());
    let op = body_operations()
        .into_iter()
        .find(|op| op.name == "login")
        .expect("transport fixture");
    let captured = Captured::default();
    let sink = captured.clone();
    let subscriber = metrilark_core::telemetry::subscriber(
        metrilark_core::telemetry::LogFormat::Json,
        Some("warn"),
        move || sink.clone(),
    )
    .expect("transport fixture");
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let mut input = request(op, Body::from("fixture-private-body"), Some(16_385));
    input.headers_mut().insert(
        "x-private-header",
        HeaderValue::from_static("fixture-private-header"),
    );
    assert_eq!(
        router
            .oneshot(input)
            .await
            .expect("transport fixture")
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let output =
        String::from_utf8(captured.0.lock().expect("logs").clone()).expect("transport fixture");
    let events: Vec<serde_json::Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).expect("transport fixture"))
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["code"], "payload_too_large");
    assert_eq!(
        events[0]["request_id"],
        "019a0000-0000-7000-8000-000000000016"
    );
    assert_eq!(events[0]["size_bytes"], 16_385);
    assert!(events[0].get("error").is_none());
    for secret in ["fixture-private-body", "fixture-private-header"] {
        assert!(!output.contains(secret));
    }
}
