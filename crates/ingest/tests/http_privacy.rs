//! The real shared server tracing layer never records credentials or payloads.
use axum::{body::Body, http::Request};
use metrilark_ingestion::{
    SourceClass,
    fingerprint::{Key, Keyring},
    http::*,
    journal::*,
};
use serde_json::json;
use std::{
    io::Write,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;

#[derive(Clone)]
struct Capture(Arc<Mutex<Vec<u8>>>);
impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
struct Writer;
impl JournalWriter for Writer {
    async fn write(&self, input: WriteInput) -> Result<WriteOutput, WriteError> {
        // A production adapter may log only closed facts; even an accidental
        // Debug of this boundary must retain the existing redaction contract.
        tracing::info!(input=?input,"journal boundary");
        Ok(WriteOutput {
            events: input
                .candidates
                .into_iter()
                .map(|event| EventResult {
                    index: event.index,
                    event_id: event.event_id,
                    outcome: EventOutcome::Accepted {
                        accepted_at: chrono::Utc::now(),
                        late: false,
                        clock_skew: false,
                    },
                })
                .collect(),
        })
    }
}
struct Paused(Resolved);
impl ControlPlane for Paused {
    async fn lookup(&self, _: &Credential) -> Lookup {
        Lookup::Resolved(self.0.clone())
    }
}
struct Control;
impl ControlPlane for Control {
    async fn lookup(&self, credential: &Credential) -> Lookup {
        tracing::info!(credential=?credential,"control boundary");
        let source = if credential.channel == KeyChannel::Public {
            SourceClass::PublicBrowser
        } else {
            SourceClass::TrustedServer
        };
        Lookup::Resolved(scope(source))
    }
}
fn scope(source_class: SourceClass) -> Resolved {
    let now = chrono::Utc::now();
    let coverage = Coverage {
        from: now - chrono::Duration::days(1),
        until: now + chrono::Duration::days(1),
    };
    Resolved {
        tenant: AuthorizedTenant {
            organization_id: uuid::Uuid::nil(),
            project_id: uuid::Uuid::nil(),
            environment_id: uuid::Uuid::nil(),
            env_kind: EnvKind::Production,
            source_class,
            generation: 1,
        },
        key_channel: if source_class == SourceClass::PublicBrowser {
            KeyChannel::Public
        } else {
            KeyChannel::Backend
        },
        project_state: ProjectState::Active,
        organization_hold: false,
        ingest_paused_at: None,
        fetched_at: tokio::time::Instant::now(),
        fetched_at_utc: now,
        plan: PlanEntitlements {
            quota: None,
            state: EntitlementState::Paid,
            ingest_allowed_from: Some(now - chrono::Duration::days(1)),
            ingest_stops_at: None,
        },
        context: Arc::new(context(coverage)),
        budget_refusal: None,
        admission: Some(RequestAdmission::Admitted { max_events: 100 }),
        key_id: uuid::Uuid::nil(),
        stale_until: None,
        not_after: None,
    }
}
fn context(coverage: Coverage) -> IngestContext {
    IngestContext {
        cp_version: 1,
        cp_valid_until: coverage.until,
        ingest_paused_at: None,
        config_version: 1,
        coverage: coverage.clone(),
        settings: Default::default(),
        tariff_versions: vec![TariffVersion {
            effective_from: coverage.from,
            version: 1,
        }],
        timezone: TimezoneState {
            timezone: chrono_tz::UTC,
            floor_date: None,
            floor_day_start: None,
            effective_at: None,
            pending: None,
        },
        salts: vec![],
        budgets: BudgetSnapshot {
            coverage,
            available_record_bytes: usize::MAX,
            available_event_keys: 100,
            available_business_keys: 100,
            durability: DurabilityMode::Synchronous,
        },
        step6: Some(Step6Witness::Admitted {
            max_new_events: 100,
        }),
        current_kid: 1,
    }
}
fn router() -> axum::Router {
    let keys = Keyring::new(
        1,
        vec![Key {
            kid: 1,
            bytes: vec![1; 32].into(),
        }],
    )
    .expect("ring");
    metrilark_server::with_request_tracing(
        ingest_router(Arc::new(Writer), Arc::new(Control), keys).expect("router"),
    )
}
#[tokio::test]
async fn real_server_logs_responses_and_metrics_are_marker_free() {
    let capture = Capture(Arc::new(Mutex::new(Vec::new())));
    let sink = capture.clone();
    let subscriber = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .without_time()
            .json()
            .with_writer(move || sink.clone())
            .finish(),
    );
    let recorder = metrilark_server::metrics::recorder_builder()
        .expect("buckets")
        .build_recorder();
    let handle = recorder.handle();
    let _local = metrics::set_default_local_recorder(&recorder);
    let app = router();
    exercise(&app, &subscriber).await;
    let logs = String::from_utf8(capture.0.lock().expect("capture").clone()).expect("utf8");
    assert!(logs.contains("request completed"));
    assert!(logs.contains("http_request"));
    assert_markers_absent(&logs);
    handle.run_upkeep();
    let metrics = handle.render();
    assert_markers_absent(&metrics);
    assert!(metrics.contains("ingest_responses_total"));
    assert!(metrics.contains("ingest_events_total"));
    assert!(metrics.contains("ingest_ack_duration_seconds_bucket{le=\"0.2\"}"));
}
async fn exercise(app: &axum::Router, subscriber: &tracing::Dispatch) {
    for (query, header, value) in [
        (
            "?pid=mlk_prod_pk_00000000000000000000000000tsp03gg&dt=private-diagnostic-marker",
            "x-unrelated",
            "private-header-marker",
        ),
        (
            "?sdk=private-sdk-marker",
            "authorization",
            "Bearer mlk_prod_sk_00000000000000000000000000000000000000000002CZclj",
        ),
        (
            "?pid=mlk_prod_pk_00000000000000000000000000tsp03gg",
            "x-unrelated",
            "private-header-marker",
        ),
    ] {
        let request = canary_request(query, header, value);
        let response = app
            .clone()
            .oneshot(request)
            .with_subscriber(subscriber.clone())
            .await
            .expect("response");
        assert!([202, 400, 403].contains(&response.status().as_u16()));
        let bytes = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .expect("body");
        assert_markers_absent(std::str::from_utf8(&bytes).expect("utf8"));
    }
}
fn canary_request(query: &str, header: &str, value: &str) -> Request<Body> {
    let mut body = json!({"schema_version":1,"event_id":"019a0015-0000-7000-8000-000000000001","name":"purchase","occurred_at":chrono::Utc::now(),
        "url":"https://private@example.net/u/203.0.113.7?token=private-url-marker",
        "properties":{"email":"private@example.net","ip":"203.0.113.7","phone":"+12025550123","token":"mlk_prod_sk_private-key-marker"}});
    if header == "authorization" {
        body["business_key"] = json!("private-business-marker");
    }
    Request::builder()
        .method("POST")
        .uri(format!("/v1/events{query}"))
        .header(
            "content-type",
            if header == "authorization" {
                "application/json"
            } else {
                "text/plain;charset=UTF-8"
            },
        )
        .header(header, value)
        .header("user-agent", "private-ua-marker")
        .header("cookie", "private-cookie-marker")
        .header("referer", "https://private-referer-marker.example/")
        .header("x-request-id", "00000000-0000-4000-8000-000000000001")
        .body(Body::from(body.to_string()))
        .expect("request")
}
fn assert_markers_absent(text: &str) {
    for marker in [
        "private@example.net",
        "203.0.113.7",
        "+12025550123",
        "private-",
        "mlk_prod_",
        "mlk_stg_",
    ] {
        assert!(!text.contains(marker), "{marker}: {text}");
    }
}

#[tokio::test]
async fn oversized_raw_query_never_reaches_logs_metrics_or_control_and_writer() {
    let capture = Capture(Arc::new(Mutex::new(Vec::new())));
    let sink = capture.clone();
    let subscriber = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .without_time()
            .json()
            .with_writer(move || sink.clone())
            .finish(),
    );
    let recorder = metrilark_server::metrics::recorder_builder()
        .expect("buckets")
        .build_recorder();
    let handle = recorder.handle();
    let _local = metrics::set_default_local_recorder(&recorder);
    let app = router();
    for request in oversized_query_requests() {
        assert_oversized_query_rejected(&app, &subscriber, request).await;
    }
    let logs = String::from_utf8(capture.0.lock().expect("capture").clone()).expect("utf8");
    handle.run_upkeep();
    assert_oversized_query_observability(&logs, &handle.render());
}

// ADR-0010 step 0 (2-25): 4096 bytes after `?` pass, one more byte is refused.
const RAW_QUERY_LIMIT: usize = 4096;
const RAW_QUERY_OVER_LIMIT: usize = RAW_QUERY_LIMIT + 1;

fn oversized_query_requests() -> [Request<Body>; 4] {
    [
        (
            "pid=mlk_prod_pk_private-marker",
            "x-unrelated",
            "private-header-marker",
        ),
        (
            "pid=%6Dlk_prod_sk_private-marker",
            "x-unrelated",
            "private-header-marker",
        ),
        (
            "sdk=private-sdk-marker",
            "authorization",
            "Bearer mlk_prod_sk_private-marker",
        ),
        (
            "sdk=private-sdk-marker",
            "x-metrilark-project",
            "mlk_prod_pk_private-marker",
        ),
    ]
    .map(|(prefix, header, value)| {
        let mut query = format!("{prefix}&dt=private-diagnostic-marker&x=");
        query.extend(std::iter::repeat_n('a', RAW_QUERY_OVER_LIMIT - query.len()));
        assert_eq!(query.len(), RAW_QUERY_OVER_LIMIT);
        canary_request(&format!("?{query}"), header, value)
    })
}
async fn assert_oversized_query_rejected(
    app: &axum::Router,
    subscriber: &tracing::Dispatch,
    request: Request<Body>,
) {
    let response = app
        .clone()
        .oneshot(request)
        .with_subscriber(subscriber.clone())
        .await
        .expect("response");
    assert_eq!(response.status(), 400);
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .expect("body");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("JSON");
    assert_eq!(body["code"], "invalid_payload");
    assert_markers_absent(std::str::from_utf8(&bytes).expect("utf8"));
}
fn assert_oversized_query_observability(logs: &str, metrics: &str) {
    assert!(logs.contains("request completed"));
    assert!(!logs.contains("control boundary"));
    assert!(!logs.contains("journal boundary"));
    assert_markers_absent(logs);
    assert_markers_absent(metrics);
    assert!(metrics.contains("status=\"400\""));
    assert!(metrics.contains("reason=\"invalid_payload\""));
    assert!(!metrics.contains("ingest_body_read_duration_seconds"));
    assert!(!metrics.contains("ingest_events_total"));
    // One closed counter per refusal: reason and channel only, never the value
    // or the length of the query.
    let rejected: Vec<_> = metrics
        .lines()
        .filter(|line| line.starts_with("ingest_rejected_total"))
        .collect();
    assert_eq!(rejected.len(), 1, "{rejected:?}");
    assert!(rejected[0].contains("reason=\"query_too_long\""));
    assert!(rejected[0].contains("channel=\"unknown\""));
    assert!(rejected[0].ends_with(" 4"), "{}", rejected[0]);
    assert_eq!(rejected[0].matches('=').count(), 2);
    assert!(!metrics.contains("4097"));
}

#[tokio::test]
async fn environment_pause_records_existing_429_reason_without_body_or_fault_metrics() {
    let recorder = metrilark_server::metrics::recorder_builder()
        .expect("buckets")
        .build_recorder();
    let handle = recorder.handle();
    let _local = metrics::set_default_local_recorder(&recorder);
    let paused = Resolved {
        ingest_paused_at: Some(chrono::Utc::now()),
        ..scope(SourceClass::TrustedServer)
    };
    let control = Paused(paused);
    let keys = Keyring::new(
        1,
        vec![Key {
            kid: 1,
            bytes: vec![1; 32].into(),
        }],
    )
    .expect("ring");
    let app = ingest_router(Arc::new(Writer), Arc::new(control), keys).expect("router");
    let request = canary_request(
        "",
        "authorization",
        "Bearer mlk_prod_sk_00000000000000000000000000000000000000000002CZclj",
    );
    let response = app.oneshot(request).await.expect("response");
    assert_eq!(response.status(), 429);
    handle.run_upkeep();
    let metrics = handle.render();
    let response_counter = metrics
        .lines()
        .find(|line| line.starts_with("ingest_responses_total{"))
        .expect("response counter");
    assert!(response_counter.contains("status=\"429\""));
    assert!(response_counter.contains("reason=\"quota_exceeded\""));
    assert!(response_counter.ends_with(" 1"));
    assert!(!metrics.contains("temporarily_unavailable"));
    assert!(!metrics.contains("ingest_body_read_duration_seconds"));
    assert!(!metrics.contains("ingest_events_total"));
    assert_markers_absent(&metrics);
}

#[tokio::test]
async fn query_at_the_limit_is_parsed_and_is_not_counted_as_rejected() {
    let recorder = metrilark_server::metrics::recorder_builder()
        .expect("buckets")
        .build_recorder();
    let handle = recorder.handle();
    let _local = metrics::set_default_local_recorder(&recorder);
    let app = router();
    let mut query = "pid=mlk_prod_pk_00000000000000000000000000tsp03gg&x=".to_owned();
    query.extend(std::iter::repeat_n('a', RAW_QUERY_LIMIT - query.len()));
    assert_eq!(query.len(), RAW_QUERY_LIMIT);
    let request = canary_request(&format!("?{query}"), "x-unrelated", "private-header-marker");
    let response = app.oneshot(request).await.expect("response");
    assert_eq!(response.status(), 202);
    handle.run_upkeep();
    assert!(!handle.render().contains("ingest_rejected_total"));
}

#[tokio::test]
async fn binary_catalogue_logs_the_matched_ingest_route_and_unmatched_404() {
    let capture = Capture(Arc::new(Mutex::new(Vec::new())));
    let sink = capture.clone();
    let subscriber = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .without_time()
            .json()
            .with_writer(move || sink.clone())
            .finish(),
    );
    let (routes, publisher) = metrilark_core::telemetry::routes::registry();
    publisher
        .publish(metrilark_ingest::ROUTES)
        .expect("binary catalogue");
    let keys = Keyring::new(
        1,
        vec![Key {
            kid: 1,
            bytes: vec![1; 32].into(),
        }],
    )
    .expect("ring");
    let router = metrilark_ingest::ingest_router_with_config(
        Arc::new(Writer),
        Arc::new(Control),
        keys,
        HttpConfig::default(),
    )
    .expect("router");
    let app = metrilark_server::with_request_tracing_and_routes(router, routes);
    for (request, status) in [
        (
            canary_request(
                "?pid=mlk_prod_pk_00000000000000000000000000tsp03gg",
                "x-unrelated",
                "marker",
            ),
            202,
        ),
        (
            Request::get("/missing?private-marker")
                .body(Body::empty())
                .expect("request"),
            404,
        ),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(request)
                .with_subscriber(subscriber.clone())
                .await
                .expect("response")
                .status(),
            status
        );
    }
    let logs = String::from_utf8(capture.0.lock().expect("capture").clone()).expect("utf8");
    let completed: Vec<serde_json::Value> = logs
        .lines()
        .map(|line| serde_json::from_str(line).expect("json"))
        .filter(|event: &serde_json::Value| event["fields"]["message"] == "request completed")
        .collect();
    assert_eq!(completed.len(), 2, "{logs}");
    assert_eq!(completed[0]["span"]["route"], "/v1/events", "{logs}");
    assert_eq!(completed[1]["span"]["route"], "[unmatched]", "{logs}");
}
