//! The HTTP layer shared by `api`, `ingest` and `worker`.
//!
//! Ops endpoints (`/healthz`, `/readyz`) live on a separate listener so that
//! the public routers never expose dependency names, and so Caddy can route a
//! whole host (such as `ingest.`) to a service without leaking them.

pub mod metrics;
#[cfg(test)]
mod privacy_tests;
pub mod process_metrics;
pub mod service;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::{MatchedPath, State};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use metrics_exporter_prometheus::PrometheusHandle;
use metrilark_core::health::{Readiness, ReadinessReport};
use metrilark_core::shutdown::Shutdown;
use metrilark_core::telemetry::{
    self,
    routes::{RoutePublisher, RouteReader},
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower_http::trace::TraceLayer;

/// Set by Caddy for every request; Rust never generates its own (ADR-0010 §2).
pub const REQUEST_ID_HEADER: &str = "x-request-id";
#[cfg(test)]
const MAX_REQUEST_ID_LEN: usize = 64;

/// `/healthz` (liveness, no dependencies), `/readyz` (all probes) and, when a
/// recorder is installed, `/metrics` (Prometheus text format).
///
/// No request logging here: health checks every few seconds would drown the
/// logs, and a failing probe already logs its reason once per check.
pub fn ops_router(readiness: Readiness, metrics: Option<PrometheusHandle>) -> Router {
    ops_router_with_drain(readiness, metrics, Arc::default())
}

/// Same as [`ops_router`]; once `draining` is set `/readyz` answers 503 at
/// once, without running probes, so a balancer stops sending traffic before
/// the listeners close (4-08 K-3). `/healthz` stays 200: the process is alive.
pub fn ops_router_with_drain(
    readiness: Readiness,
    metrics: Option<PrometheusHandle>,
    draining: Arc<AtomicBool>,
) -> Router {
    let router = Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .with_state(OpsState {
            readiness: Arc::new(readiness),
            draining,
        });
    match metrics {
        Some(handle) => router.merge(
            Router::new()
                .route("/metrics", get(render_metrics))
                .with_state(handle),
        ),
        None => router,
    }
}

const PROMETHEUS_TEXT: &str = "text/plain; version=0.0.4; charset=utf-8";

async fn render_metrics(State(handle): State<PrometheusHandle>) -> impl IntoResponse {
    // Without the exporter's own HTTP listener nothing drains histogram
    // buffers in the background; do it on each scrape.
    handle.run_upkeep();
    process_metrics::publish();
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(PROMETHEUS_TEXT),
        )],
        handle.render(),
    )
}

async fn healthz() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

#[derive(Clone)]
struct OpsState {
    readiness: Arc<Readiness>,
    draining: Arc<AtomicBool>,
}

async fn readyz(State(state): State<OpsState>) -> (StatusCode, Json<ReadinessReport>) {
    if state.draining.load(Ordering::SeqCst) {
        let report = ReadinessReport {
            ready: false,
            checks: BTreeMap::new(),
        };
        return (StatusCode::SERVICE_UNAVAILABLE, Json(report));
    }
    let report = state.readiness.check().await;
    let status = if report.ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(report))
}

/// Request logging for public routers.
///
/// Spans carry the route template, never the raw URI with its query string,
/// which may hold identifiers or tokens (ticket 0-17), plus Caddy's request
/// id. Each response, 5xx included, is logged once at INFO with its status:
/// load shedding (503) is expected behaviour, and handlers log real errors
/// themselves with their cause.
pub fn with_request_tracing(router: Router) -> Router {
    with_request_tracing_and_routes(router, telemetry::startup_routes().clone())
}

pub fn with_request_tracing_and_routes(router: Router, routes: RouteReader) -> Router {
    router.layer(
        TraceLayer::new_for_http()
            .make_span_with(move |request: &Request<_>| {
                let route = request
                    .extensions()
                    .get::<MatchedPath>()
                    .map_or(telemetry::routes::UNMATCHED, |path| {
                        routes.resolve(path.as_str())
                    });
                // Without Caddy's header the field stays empty and is not
                // logged; an empty string would show up as "[redacted]".
                let span = tracing::info_span!(
                    "http_request",
                    method = request.method().as_str(),
                    route,
                    request_id = tracing::field::Empty
                );
                if let Some(id) = request_id(request.headers()) {
                    span.record("request_id", id);
                }
                span
            })
            .on_response(
                |response: &axum::response::Response,
                 latency: std::time::Duration,
                 _span: &tracing::Span| {
                    tracing::info!(
                        status = response.status().as_u16(),
                        latency = latency.as_secs_f64() * 1000.0,
                        "request completed"
                    );
                },
            )
            .on_failure(()),
    )
}

/// Route construction and the registry snapshot share exactly the same literal.
/// Opaque routers (the legacy `Spec.public`) cannot prove any route templates.
#[derive(Debug, Default)]
pub struct RegisteredRouter {
    router: Router,
    templates: Vec<&'static str>,
}
impl RegisteredRouter {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn route(mut self, template: &'static str, route: axum::routing::MethodRouter) -> Self {
        self.router = self.router.route(template, route);
        self.templates.push(template);
        self
    }
    pub fn into_parts(self) -> (Router, Vec<&'static str>) {
        (self.router, self.templates)
    }
    pub fn traced(
        self,
        reader: RouteReader,
        publisher: &RoutePublisher,
    ) -> Result<Router, telemetry::routes::AlreadyPublished> {
        warn_dropped_routes(publisher.publish(self.templates)?);
        Ok(with_request_tracing_and_routes(self.router, reader))
    }
}

pub(crate) fn warn_dropped_routes(dropped: usize) {
    if dropped > 0 {
        tracing::warn!(dropped_routes = dropped as u64, "route templates dropped");
    }
}

/// Caddy's request id: exactly one header holding a UUID. A direct request
/// that bypasses Caddy (local development) has none; a repeated header is
/// ambiguous and counts as none too.
pub fn request_id(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(REQUEST_ID_HEADER).iter();
    let id = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    Some(id).filter(|id| telemetry::redact::uuid(id, false))
}

/// Binds first, so a taken port fails start-up instead of a later task.
pub async fn bind(name: &'static str, addr: SocketAddr) -> std::io::Result<Listener> {
    let listener = TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?.to_string();
    tracing::info!(
        listener = name,
        local_addr = local_addr.as_str(),
        "listening"
    );
    Ok(Listener { name, listener })
}

#[derive(Debug)]
pub struct Listener {
    name: &'static str,
    listener: TcpListener,
}

impl Listener {
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves until `shutdown` fires, then waits for in-flight requests.
    pub async fn serve(self, router: Router, shutdown: Shutdown) -> std::io::Result<()> {
        axum::serve(
            self.listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown.requested())
        .await?;
        tracing::info!(listener = self.name, "stopped");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::HeaderValue;
    use metrilark_core::health::{Probe, ProbeError, ProbeFuture};
    use std::time::Duration;
    use tower::ServiceExt;

    struct Fixed(bool);

    impl Probe for Fixed {
        fn name(&self) -> &'static str {
            "control_db"
        }

        fn check(&self) -> ProbeFuture<'_> {
            let healthy = self.0;
            Box::pin(async move {
                if healthy {
                    Ok(())
                } else {
                    Err(ProbeError::new("password authentication failed"))
                }
            })
        }
    }

    fn router(healthy: bool) -> Router {
        ops_router(
            Readiness::new(vec![Arc::new(Fixed(healthy))], Duration::from_millis(500)),
            None,
        )
    }

    async fn get_json(router: Router, path: &str) -> (StatusCode, Value) {
        let response = router
            .oneshot(
                Request::get(path)
                    .body(Body::empty())
                    .expect("valid request"),
            )
            .await
            .expect("infallible");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body");
        (status, serde_json::from_slice(&bytes).expect("json body"))
    }

    #[tokio::test]
    async fn healthz_is_ok_even_when_dependencies_are_down() {
        let (status, body) = get_json(router(false), "/healthz").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "status": "ok" }));
    }

    #[tokio::test]
    async fn readyz_is_ok_when_probes_pass() {
        let (status, body) = get_json(router(true), "/readyz").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({ "ready": true, "checks": { "control_db": "ok" } })
        );
    }

    #[tokio::test]
    async fn readyz_is_503_and_hides_error_detail() {
        let (status, body) = get_json(router(false), "/readyz").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body,
            json!({ "ready": false, "checks": { "control_db": "failed" } })
        );
        assert!(!body.to_string().contains("password"));
    }

    #[tokio::test]
    async fn metrics_are_served_when_a_recorder_exists() {
        use crate::metrics::{HTTP_DURATION, recorder_builder};
        use ::metrics::with_local_recorder;

        let recorder = recorder_builder().expect("buckets").build_recorder();
        let handle = recorder.handle();
        with_local_recorder(&recorder, || {
            ::metrics::histogram!(HTTP_DURATION, "route" => "/x").record(0.3);
        });
        let response = ops_router(
            Readiness::new(Vec::new(), Duration::from_millis(500)),
            Some(handle),
        )
        .oneshot(Request::get("/metrics").body(Body::empty()).expect("valid"))
        .await
        .expect("infallible");
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response.headers()[header::CONTENT_TYPE]
                .to_str()
                .expect("ascii")
                .starts_with("text/plain; version=0.0.4")
        );
        let body = to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body");
        let text = String::from_utf8(body.to_vec()).expect("utf-8");
        assert!(
            text.contains(r#"http_server_request_duration_seconds_bucket{route="/x",le="0.2"} 0"#),
            "{text}"
        );
        assert!(
            text.contains(r#"http_server_request_duration_seconds_bucket{route="/x",le="1"} 1"#),
            "{text}"
        );
    }

    #[tokio::test]
    async fn unknown_path_is_404() {
        let response = router(true)
            .oneshot(Request::get("/metrics").body(Body::empty()).expect("valid"))
            .await
            .expect("infallible");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    fn headers_with(value: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(REQUEST_ID_HEADER, HeaderValue::from_static(value));
        headers
    }

    #[test]
    fn caddy_uuid_is_accepted_as_request_id() {
        let uuid = "0b9f8a62-7c1e-4f6a-9d1b-2f6c3a7e8d90";
        assert_eq!(request_id(&headers_with(uuid)), Some(uuid));
    }

    #[test]
    fn malformed_request_id_is_ignored() {
        assert_eq!(request_id(&headers_with("a b")), None);
        assert_eq!(request_id(&headers_with("")), None);
        assert_eq!(request_id(&HeaderMap::new()), None);
        let long = "a".repeat(MAX_REQUEST_ID_LEN + 1);
        let mut headers = HeaderMap::new();
        headers.insert(
            REQUEST_ID_HEADER,
            HeaderValue::from_str(&long).expect("ascii"),
        );
        assert_eq!(request_id(&headers), None);
    }

    #[test]
    fn repeated_request_id_header_is_ignored() {
        let uuid = "0b9f8a62-7c1e-4f6a-9d1b-2f6c3a7e8d90";
        let mut headers = headers_with(uuid);
        headers.append(REQUEST_ID_HEADER, HeaderValue::from_static(uuid));
        assert_eq!(request_id(&headers), None);
    }
}
