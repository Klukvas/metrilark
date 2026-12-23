use super::{super::*, limits::scripted, support::*};
use crate::SourceClass;
use axum::{body::Body, http::Request};
use std::sync::atomic::Ordering;

const QUERY_LIMIT: usize = 4096;
// Every pair costs a byte plus the `&` between pairs: ceil(4096 / 2).
const PAIR_LIMIT: usize = 2048;

fn padded_query(prefix: &str, bytes: usize) -> String {
    let mut query = format!("{prefix}&x=");
    query.extend(std::iter::repeat_n('a', bytes - query.len()));
    query
}

#[tokio::test]
async fn raw_query_limit_is_inclusive_for_simple_and_header_paths() {
    for source in [SourceClass::PublicBrowser, SourceClass::TrustedServer] {
        for simple in [false, true] {
            if simple && source == SourceClass::TrustedServer {
                continue;
            }
            let h = Harness::new(source);
            let prefix = if simple {
                format!("pid={PUBLIC}")
            } else {
                "sdk=invalid&sdk=also-invalid".to_owned()
            };
            let query = padded_query(&prefix, QUERY_LIMIT);
            assert_eq!(query.len(), QUERY_LIMIT);
            let mut req = if simple {
                Request::builder()
                    .method("POST")
                    .header("content-type", "text/plain;charset=UTF-8")
                    .body(Body::from(event().to_string()))
                    .expect("request")
            } else {
                request(source, event().to_string())
            };
            *req.uri_mut() = format!("{EVENTS_PATH}?{query}").parse().expect("URI");
            assert_eq!(call(&h.router, req).await.0, 202);
            assert_eq!(h.control.lookups(), 1);
            assert_eq!(h.writer.calls(), 1);
        }
    }
}

#[tokio::test]
async fn oversized_raw_query_precedes_every_other_early_rejection() {
    let bearer = format!("Bearer {BACKEND}");
    let cases = [
        (
            format!("pid={PUBLIC}"),
            vec![("content-type", "text/plain")],
        ),
        (
            "sdk=browser/1.0".to_owned(),
            vec![("authorization", bearer.as_str())],
        ),
        ("pid=%6Dlk_prod_sk_private-marker".to_owned(), vec![]),
        ("x=private-marker".to_owned(), vec![]),
        (format!("pid={PUBLIC}&pid={PUBLIC}&dt=a&dt=b"), vec![]),
        (
            format!("pid={PUBLIC}"),
            vec![("authorization", "Bearer mlk_prod_pk_private-marker")],
        ),
    ];
    for (prefix, headers) in cases {
        let h = Harness::with(Resolved {
            ingest_paused_at: Some(now()),
            ..resolved(SourceClass::PublicBrowser)
        });
        let query = padded_query(&prefix, QUERY_LIMIT + 1);
        let (body, polls) = scripted(vec![], true);
        let mut builder = Request::builder()
            .method("POST")
            .uri(format!("{EVENTS_PATH}?{query}"));
        for (name, value) in headers {
            builder = builder.header(name, value);
        }
        let (status, _, response) = call(&h.router, builder.body(body).expect("request")).await;
        assert_eq!(status, 400);
        assert_eq!(response["code"], "invalid_payload");
        assert!(response.get("details").is_none());
        for marker in ["private-marker", "mlk_prod_", "pid=", "%6Dlk"] {
            assert!(!response.to_string().contains(marker));
        }
        assert_eq!(h.control.lookups(), 0);
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        assert_eq!(h.writer.calls(), 0);
    }
}

#[tokio::test]
async fn repeated_unknown_parameters_and_sdk_keep_bounded_decoding_and_priorities() {
    let flood = "x=a&".repeat((QUERY_LIMIT - 128) / 4);
    for (tail, expected) in [
        (format!("pid={PUBLIC}&sdk=a&sdk=b"), 202),
        (format!("pid={PUBLIC}&%70id={PUBLIC}"), 400),
        (format!("pid={PUBLIC}&%64t=a&dt=b"), 400),
        (
            format!("pid={PUBLIC}&pid=%6Dlk_prod_sk_private-marker"),
            403,
        ),
    ] {
        let query = format!("{flood}{tail}");
        assert!(query.len() <= QUERY_LIMIT);
        let h = Harness::new(SourceClass::PublicBrowser);
        let req = Request::builder()
            .method("POST")
            .uri(format!("{EVENTS_PATH}?{query}"))
            .header("content-type", "text/plain")
            .body(Body::from(event().to_string()))
            .expect("request");
        // Wall-clock check: a Tokio timeout cannot preempt synchronous decoding.
        let started = std::time::Instant::now();
        let (status, _, _) = call(&h.router, req).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(status, expected);
        assert_eq!(h.control.lookups(), usize::from(expected == 202));
        assert_eq!(h.writer.calls(), usize::from(expected == 202));
    }
}

#[tokio::test]
async fn maximum_pair_count_is_not_truncated_or_rejected() {
    // 2048 nonempty pairs, with the meaningful final pair at the decode bound.
    // dt needs two bytes, so 2047 one-byte pairs plus dt uses exactly 4096.
    let query = format!("{}dt", "x&".repeat(PAIR_LIMIT - 1));
    assert_eq!(
        query.split('&').filter(|pair| !pair.is_empty()).count(),
        PAIR_LIMIT
    );
    assert_eq!(query.len(), QUERY_LIMIT);
    let h = Harness::new(SourceClass::PublicBrowser);
    let mut req = request(SourceClass::PublicBrowser, Body::empty());
    *req.uri_mut() = format!("{EVENTS_PATH}?{query}").parse().expect("URI");
    let started = std::time::Instant::now();
    let (status, _, response) = call(&h.router, req).await;
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(status, 400);
    assert_eq!(response["code"], "diagnostic_token_invalid");
    assert_eq!(h.control.lookups(), 1);
    assert_eq!(h.writer.calls(), 0);
}

const SK_TAIL: &str = "pid=mlk_prod_sk_00000000000000000000000000000000000000000002CZclj";

fn with_query(mut req: Request<Body>, query: &str) -> Request<Body> {
    *req.uri_mut() = format!("{EVENTS_PATH}?{query}").parse().expect("URI");
    req
}
/// `prefix` plus filler to exactly `bytes`, using `%61` units so that decoding
/// would shrink the string to a third: only the raw length may decide.
fn encoded_query(prefix: &str, bytes: usize) -> String {
    let mut query = format!("{prefix}&x=");
    while query.len() + 3 <= bytes {
        query.push_str("%61");
    }
    query.extend(std::iter::repeat_n('a', bytes - query.len()));
    assert_eq!(query.len(), bytes);
    query
}

#[tokio::test]
async fn percent_escapes_count_three_bytes_at_the_4096_boundary() {
    for (bytes, status) in [(QUERY_LIMIT, 202), (QUERY_LIMIT + 1, 400)] {
        let h = Harness::new(SourceClass::PublicBrowser);
        let query = encoded_query("sdk=browser/1.0", bytes);
        // The decoded form is far below 4096 bytes in both cases.
        let req = with_query(
            request(SourceClass::PublicBrowser, event().to_string()),
            &query,
        );
        let (actual, _, body) = call(&h.router, req).await;
        assert_eq!(actual, status);
        if status == 400 {
            assert_eq!(body["code"], "invalid_payload");
            assert!(body.get("details").is_none());
            assert_eq!(h.control.lookups(), 0);
        }
    }
}

#[tokio::test]
async fn secret_key_after_the_limit_is_400_never_403() {
    // Within 4096 bytes the tail `sk` is 403; one byte more it is never decoded.
    for (bytes, status, code) in [
        (QUERY_LIMIT, 403, "wrong_key_type"),
        (QUERY_LIMIT + 1, 400, "invalid_payload"),
    ] {
        let h = Harness::new(SourceClass::PublicBrowser);
        let mut query = String::from("x=");
        query.extend(std::iter::repeat_n('a', bytes - SK_TAIL.len() - 3));
        query.push_str(&format!("&{SK_TAIL}"));
        assert_eq!(query.len(), bytes);
        let req = with_query(request(SourceClass::PublicBrowser, Body::empty()), &query);
        let (actual, _, body) = call(&h.router, req).await;
        assert_eq!((actual, body["code"].as_str()), (status, Some(code)));
        assert!(!body.to_string().contains("mlk_"));
        assert_eq!(h.control.lookups(), 0);
    }
}

fn oversized_variants(bearer: &str) -> Vec<Request<Body>> {
    let long = |prefix: &str| encoded_query(prefix, QUERY_LIMIT + 1);
    let plain = |query: String, headers: Vec<(&str, &str)>| {
        let mut builder = Request::builder()
            .method("POST")
            .uri(format!("{EVENTS_PATH}?{query}"));
        for (name, value) in headers {
            builder = builder.header(name, value);
        }
        builder
            .body(Body::from(event().to_string()))
            .expect("request")
    };
    vec![
        plain(long("x=1"), vec![]),
        plain(long(SK_TAIL), vec![("content-type", "text/plain")]),
        plain(
            long(&format!("pid={PUBLIC}")),
            vec![("content-type", "text/plain")],
        ),
        plain(long("pid=%6Dlk_stg_sk_other-marker"), vec![]),
        plain(long("dt=a&dt=b"), vec![("content-encoding", "gzip")]),
        plain(
            long("sdk=browser/1.0"),
            vec![("x-metrilark-project", PUBLIC)],
        ),
        plain(long("sdk=browser/1.0"), vec![("authorization", bearer)]),
        plain(
            long("sdk=browser/1.0"),
            vec![("x-metrilark-project", "mlk_prod_sk_private-marker")],
        ),
        plain(
            long("sdk=x"),
            vec![("authorization", "Bearer mlk_prod_pk_private-marker")],
        ),
    ]
}

#[tokio::test]
async fn oversized_response_is_byte_identical_whatever_the_input() {
    let bearer = format!("Bearer {BACKEND}");
    let mut seen = Vec::new();
    for source in [SourceClass::PublicBrowser, SourceClass::TrustedServer] {
        // Known, unknown, paused and unavailable credentials must not matter.
        for lookup in [
            Lookup::Resolved(resolved(source)),
            Lookup::Unknown,
            Lookup::Unavailable,
            Lookup::Resolved(Resolved {
                ingest_paused_at: Some(now()),
                ..resolved(source)
            }),
        ] {
            let h = Harness::new(source);
            h.control.set_lookup(lookup);
            for req in oversized_variants(&bearer) {
                seen.push(call_raw(&h.router, req).await);
            }
            assert_eq!(h.control.lookups(), 0);
            assert_eq!(h.writer.calls(), 0);
        }
    }
    let (status, headers, body) = seen[0].clone();
    assert_eq!(status, 400);
    assert!(!headers.iter().any(|(name, _)| name == "retry-after"));
    assert_eq!(
        std::str::from_utf8(&body).expect("utf8"),
        r#"{"code":"invalid_payload","message":"Event rejected. Check the payload."}"#
    );
    assert!(seen.len() >= 72);
    assert!(seen.iter().all(|response| *response == seen[0]));
}

#[tokio::test]
async fn query_too_long_counts_one_closed_counter_without_values_or_length() {
    let recorder = super::recorder::CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let bearer = format!("Bearer {BACKEND}");
    let h = Harness::new(SourceClass::PublicBrowser);
    // Boundary request is parsed, not rejected: no counter.
    let ok = encoded_query("sdk=browser/1.0", QUERY_LIMIT);
    let req = with_query(
        request(SourceClass::PublicBrowser, event().to_string()),
        &ok,
    );
    assert_eq!(call(&h.router, req).await.0, 202);
    assert_eq!(
        recorder.total(
            "ingest_rejected_total",
            &[("reason", "query_too_long"), ("channel", "unknown")]
        ),
        0
    );
    let variants = oversized_variants(&bearer);
    let count = variants.len() as u64;
    for req in variants {
        assert_eq!(call(&h.router, req).await.0, 400);
    }
    let labels = [("reason", "query_too_long"), ("channel", "unknown")];
    assert_eq!(recorder.total("ingest_rejected_total", &labels), count);
    assert_eq!(
        recorder.total(
            "ingest_responses_total",
            &[("status", "400"), ("reason", "invalid_payload")]
        ),
        count
    );
    let text = recorder.text();
    for marker in ["mlk_", "private-marker", "4097", "4096", "other-marker"] {
        assert!(!text.contains(marker), "{marker}");
    }
}
