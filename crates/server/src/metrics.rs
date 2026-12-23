//! Prometheus metrics (ADR-0009): one in-process recorder per binary, read
//! through `/metrics` on the ops listener. Caddy never routes the ops
//! listener, so the endpoint is reachable only on the internal address.
//!
//! Labels are closed sets only: route templates, a fixed list of methods and
//! status classes. No ids, no user strings (ticket 1-11).

use std::time::Instant;

use axum::Router;
use axum::extract::{MatchedPath, Request};
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use metrics_exporter_prometheus::{BuildError, PrometheusBuilder, PrometheusHandle};

/// Duration of every request on a public router, in seconds.
pub const HTTP_DURATION: &str = "http_server_request_duration_seconds";

/// Shared histogram buckets, seconds. The SLO targets of
/// docs/operations/README.md (0.2, 1, 3 and 5 s) are bucket bounds, so
/// "share of requests under the target" is read without interpolation. SLO
/// metrics of 2-02 and 3-04 use the same set.
pub const DURATION_BUCKETS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.2, 0.25, 0.5, 1.0, 2.5, 3.0, 5.0, 10.0, 25.0,
];

/// Route label of a request no route matched (404 fallback).
pub const UNMATCHED_ROUTE: &str = "unmatched";

/// Installs the global recorder. Call once per process.
pub fn install_recorder() -> Result<PrometheusHandle, BuildError> {
    recorder_builder()?.install_recorder()
}

/// The builder `install_recorder` uses; tests build a local recorder from it.
pub fn recorder_builder() -> Result<PrometheusBuilder, BuildError> {
    PrometheusBuilder::new().set_buckets(DURATION_BUCKETS)
}

/// Records [`HTTP_DURATION`] for every request of `router`, including the
/// 404 fallback. The time runs until the response head is ready.
pub fn with_http_metrics(router: Router) -> Router {
    router.layer(middleware::from_fn(record_duration))
}

async fn record_duration(request: Request, next: Next) -> Response {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or(UNMATCHED_ROUTE, MatchedPath::as_str)
        .to_owned();
    let method = method_label(request.method());
    let started = Instant::now();
    let response = next.run(request).await;
    metrics::histogram!(
        HTTP_DURATION,
        "route" => route,
        "method" => method,
        "status_class" => status_class(response.status()),
    )
    .record(started.elapsed().as_secs_f64());
    response
}

/// Any method outside the standard list becomes `other`, so a client cannot
/// mint label values.
pub fn method_label(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::PATCH => "PATCH",
        Method::DELETE => "DELETE",
        Method::OPTIONS => "OPTIONS",
        _ => "other",
    }
}

pub fn status_class(status: StatusCode) -> &'static str {
    match status.as_u16() {
        100..=199 => "1xx",
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        _ => "5xx",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::routing::get;
    use tower::ServiceExt;

    async fn send(router: &Router, path: &str) -> StatusCode {
        router
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).expect("valid"))
            .await
            .expect("infallible")
            .status()
    }

    /// The label is the route template, never the path a client sent.
    #[tokio::test]
    async fn requests_are_labelled_by_route_template() {
        let recorder = recorder_builder().expect("buckets").build_recorder();
        let handle = recorder.handle();
        let _local = metrics::set_default_local_recorder(&recorder);
        let router = with_http_metrics(Router::new().route("/p/{id}", get(|| async { "ok" })));

        assert_eq!(send(&router, "/p/secret-42?q=1").await, StatusCode::OK);
        assert_eq!(
            send(&router, "/nope/secret-43").await,
            StatusCode::NOT_FOUND
        );

        let text = handle.render();
        let counts: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("http_server_request_duration_seconds_count"))
            .collect();
        assert_eq!(counts.len(), 2, "{text}");
        assert!(text.contains(r#"route="/p/{id}""#), "{text}");
        assert!(text.contains(r#"route="unmatched""#), "{text}");
        assert!(!text.contains("secret-4"), "{text}");
    }

    #[test]
    fn slo_targets_are_bucket_bounds() {
        for target in [0.2, 1.0, 3.0, 5.0] {
            assert!(DURATION_BUCKETS.contains(&target), "{target} s");
        }
        assert_eq!(DURATION_BUCKETS.first(), Some(&0.005));
        assert_eq!(DURATION_BUCKETS.last(), Some(&25.0));
        assert!(DURATION_BUCKETS.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn unknown_methods_share_one_label() {
        let custom = Method::from_bytes(b"MLK_PROD_SK_X").expect("token");
        assert_eq!(method_label(&custom), "other");
        assert_eq!(method_label(&Method::POST), "POST");
    }

    #[test]
    fn statuses_collapse_to_classes() {
        assert_eq!(status_class(StatusCode::ACCEPTED), "2xx");
        assert_eq!(status_class(StatusCode::NOT_FOUND), "4xx");
        assert_eq!(status_class(StatusCode::SERVICE_UNAVAILABLE), "5xx");
    }
}
