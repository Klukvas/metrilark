use super::*;
use axum::body::Body;
use std::io::{self, Write};
use std::sync::Mutex;
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);
impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("sink").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn bind_logs_a_concrete_listener_address_without_debug_formatting() {
    let sink = Captured::default();
    let writer = sink.clone();
    let subscriber = telemetry::subscriber(telemetry::LogFormat::Json, Some("info"), move || {
        writer.clone()
    })
    .expect("subscriber");
    let listener = bind("public", "127.0.0.1:0".parse().expect("address"))
        .with_subscriber(subscriber)
        .await
        .expect("bind");
    let expected = listener.local_addr().expect("bound address").to_string();
    drop(listener);
    let output = String::from_utf8(sink.0.lock().expect("sink").clone()).expect("UTF-8");
    let event: Value = serde_json::from_str(output.trim()).expect("one listening event");
    assert_eq!(event["message"], "listening");
    assert_eq!(event["listener"], "public");
    assert_eq!(event["local_addr"], expected);
}

#[tokio::test]
async fn actual_registered_routes_require_secondary_safe_templates() {
    for format in [telemetry::LogFormat::Json, telemetry::LogFormat::Pretty] {
        let (reader, publisher) = telemetry::routes::registry();
        let router = RegisteredRouter::new()
            .route("/mlk_prod_sk_canary_route", get(|| async { "ok" }))
            .route("/mlk_stg_dt_canary_route", get(|| async { "ok" }))
            .route("/mlk_prod_pk_public", get(|| async { "ok" }))
            .traced(reader.clone(), &publisher)
            .expect("publish");
        let sink = Captured::default();
        let writer = sink.clone();
        let subscriber = telemetry::subscriber_with_routes(
            format,
            Some("trace"),
            move || writer.clone(),
            reader,
        )
        .expect("subscriber");
        async {
            for path in [
                "/mlk_prod_sk_canary_route",
                "/mlk_stg_dt_canary_route",
                "/mlk_prod_pk_public",
            ] {
                let response = router
                    .clone()
                    .oneshot(Request::get(path).body(Body::empty()).expect("request"))
                    .await
                    .expect("response");
                assert_eq!(response.status(), StatusCode::OK);
            }
        }
        .with_subscriber(subscriber)
        .await;
        let output = String::from_utf8(sink.0.lock().expect("sink").clone()).expect("UTF-8");
        let captured: Vec<Value> = serde_json::Deserializer::from_str(&output)
            .into_iter::<Value>()
            .map(|item| item.expect("event"))
            .collect();
        assert_eq!(captured.len(), 3);
        for (event, expected) in captured.iter().zip([
            telemetry::routes::UNMATCHED,
            telemetry::routes::UNMATCHED,
            "/mlk_prod_pk_public",
        ]) {
            assert_eq!(event["span"]["route"], expected);
        }
        assert!(!output.contains("canary_route"), "{output}");
    }
}

#[tokio::test]
async fn real_axum_template_registry_fallback_and_numeric_response_fields() {
    let (reader, publisher) = telemetry::routes::registry();
    let registered = RegisteredRouter::new().route("/p/{id}", get(|| async { "ok" }));
    let before = with_request_tracing_and_routes(registered.router.clone(), reader.clone());
    let sink = Captured::default();
    let writer = sink.clone();
    let subscriber = telemetry::subscriber_with_routes(
        telemetry::LogFormat::Json,
        Some("trace"),
        move || writer.clone(),
        reader.clone(),
    )
    .expect("subscriber");
    async {
        let response = before
            .oneshot(
                Request::get("/p/canary-private-before?q=canary-query")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let router = registered
            .traced(reader.clone(), &publisher)
            .expect("publish before serving");
        for (path, expected) in [
            ("/p/canary-private-id?q=canary-query", StatusCode::OK),
            ("/canary-missing?q=canary-query", StatusCode::NOT_FOUND),
        ] {
            let response = router
                .clone()
                .oneshot(
                    Request::get(path)
                        .header(REQUEST_ID_HEADER, "550e8400-e29b-41d4-a716-446655440000")
                        .body(Body::empty())
                        .expect("request"),
                )
                .await
                .expect("response");
            assert_eq!(response.status(), expected);
        }
    }
    .with_subscriber(subscriber)
    .await;
    let output = String::from_utf8(sink.0.lock().expect("sink").clone()).expect("utf8");
    let events: Vec<Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON"))
        .collect();
    assert_eq!(events.len(), 3, "{output}");
    for (event, expected) in events.iter().zip([
        telemetry::routes::UNMATCHED,
        "/p/{id}",
        telemetry::routes::UNMATCHED,
    ]) {
        assert_eq!(event["message"], "request completed");
        assert_eq!(event["span"]["route"], expected, "{event}");
        assert_eq!(event["span"]["method"], "GET");
        assert!(event["status"].is_number() && event["latency"].is_number());
    }
    assert_eq!(
        events[1]["span"]["request_id"],
        "550e8400-e29b-41d4-a716-446655440000"
    );
    assert!(
        !output.contains("canary-") && !output.contains("?q="),
        "{output}"
    );
    assert!(publisher.publish(["/p/{id}", "/private"]).is_err());
    assert_eq!(reader.resolve("/private"), telemetry::routes::UNMATCHED);
    assert_eq!(
        telemetry::routes::RouteReader::default().resolve("/p/{id}"),
        telemetry::routes::UNMATCHED
    );
}

#[tokio::test]
async fn request_id_is_absent_without_a_valid_caddy_header_and_kept_with_it() {
    let (reader, publisher) = telemetry::routes::registry();
    let router = RegisteredRouter::new()
        .route("/p/{id}", get(|| async { "ok" }))
        .traced(reader.clone(), &publisher)
        .expect("publish");
    let sink = Captured::default();
    let writer = sink.clone();
    let subscriber = telemetry::subscriber_with_routes(
        telemetry::LogFormat::Json,
        Some("info"),
        move || writer.clone(),
        reader,
    )
    .expect("subscriber");
    async {
        const ID: &str = "550e8400-e29b-41d4-a716-446655440000";
        let headers: [&[&str]; 4] = [&[], &["a b"], &[ID, ID], &[ID]];
        for values in headers {
            let mut request = Request::get("/p/1");
            for value in values {
                request = request.header(REQUEST_ID_HEADER, *value);
            }
            let response = router
                .clone()
                .oneshot(request.body(Body::empty()).expect("request"))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK);
        }
    }
    .with_subscriber(subscriber)
    .await;
    let output = String::from_utf8(sink.0.lock().expect("sink").clone()).expect("UTF-8");
    let events: Vec<Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON"))
        .collect();
    assert_eq!(events.len(), 4, "{output}");
    for event in &events[..3] {
        let span = event["span"].as_object().expect("span");
        assert!(!span.contains_key("request_id"), "{output}");
    }
    assert!(!output.contains(telemetry::redact::REDACTED), "{output}");
    assert_eq!(
        events[3]["span"]["request_id"],
        "550e8400-e29b-41d4-a716-446655440000"
    );
}

#[test]
fn dropped_route_warning_contains_only_the_numeric_count() {
    let sink = Captured::default();
    let writer = sink.clone();
    let subscriber = telemetry::subscriber(telemetry::LogFormat::Json, Some("trace"), move || {
        writer.clone()
    })
    .expect("subscriber");
    tracing::subscriber::with_default(subscriber, || {
        super::warn_dropped_routes(0);
        super::warn_dropped_routes(1);
    });
    let output = String::from_utf8(sink.0.lock().expect("sink").clone()).expect("UTF-8");
    let event: Value = serde_json::from_str(output.trim()).expect("one event");
    assert_eq!(event["message"], "route templates dropped");
    assert_eq!(event["dropped_routes"], 1);
    assert_eq!(event["level"], "WARN");
    assert_eq!(event.as_object().expect("object").len(), 5);
}
