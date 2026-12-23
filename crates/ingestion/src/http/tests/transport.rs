use super::{super::*, limits::scripted, support::*};
use crate::SourceClass;
use axum::http::Request;
use std::sync::atomic::Ordering;

async fn early_error(h: &Harness, uri: &str, headers: &[(&str, &str)], status: u16, code: &str) {
    let (body, polls) = scripted(vec![], true);
    let mut builder = Request::builder().method("POST").uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let (actual, _, body) = call(&h.router, builder.body(body).expect("request")).await;
    assert_eq!(actual, status, "{uri} {headers:?}");
    assert_eq!(body["code"], code);
    assert_eq!(polls.load(Ordering::SeqCst), 0);
    assert_eq!(h.control.lookups(), 0);
    assert_eq!(h.writer.calls(), 0);
}

#[tokio::test]
async fn credential_conflicts_and_repeats_precede_media_and_lookup() {
    let h = Harness::new(SourceClass::PublicBrowser);
    let pid = format!("{EVENTS_PATH}?pid={PUBLIC}");
    let bearer = format!("Bearer {BACKEND}");
    for (uri, headers) in [
        (pid.as_str(), vec![("x-metrilark-project", PUBLIC)]),
        (pid.as_str(), vec![("authorization", bearer.as_str())]),
        (
            EVENTS_PATH,
            vec![
                ("x-metrilark-project", PUBLIC),
                ("authorization", bearer.as_str()),
                ("content-type", "application/json"),
            ],
        ),
        (
            format!("{pid}&pid={PUBLIC}").as_str(),
            vec![("content-type", "application/xml")],
        ),
    ] {
        early_error(&h, uri, &headers, 400, "invalid_payload").await;
    }
    early_error(
        &h,
        &format!("{pid}&dt=first&dt=second"),
        &[("content-type", "application/xml")],
        400,
        "diagnostic_token_invalid",
    )
    .await;
    early_error(
        &h,
        "/v1/events?dt=first&dt=second",
        &[("content-type", "application/xml")],
        401,
        "unauthorized",
    )
    .await;
}

#[tokio::test]
async fn every_wrong_literal_channel_wins_over_conflicts_repeats_and_media() {
    let h = Harness::new(SourceClass::PublicBrowser);
    for (uri, headers) in [
        (
            format!("{EVENTS_PATH}?pid={PUBLIC}&pid=%6Dlk_prod_sk_bad"),
            vec![("content-type", "application/json")],
        ),
        (
            format!("{EVENTS_PATH}?pid={PUBLIC}&dt=a&dt=b"),
            vec![("x-metrilark-project", "mlk_stg_sk_bad")],
        ),
        (
            format!("{EVENTS_PATH}?pid={PUBLIC}"),
            vec![
                ("authorization", "Bearer invalid"),
                ("authorization", "Bearer mlk_prod_pk_bad"),
            ],
        ),
        (
            EVENTS_PATH.to_owned(),
            vec![
                ("x-metrilark-project", PUBLIC),
                ("x-metrilark-project", "mlk_prod_sk_bad"),
            ],
        ),
    ] {
        early_error(&h, &uri, &headers, 403, "wrong_key_type").await;
    }
}

#[tokio::test]
async fn unsupported_media_precedes_format_unknown_unavailable_and_pause() {
    for lookup in [Lookup::Unknown, Lookup::Unavailable] {
        let h = Harness::new(SourceClass::PublicBrowser);
        h.control.set_lookup(lookup);
        for raw in [PUBLIC, "bad"] {
            early_error(
                &h,
                EVENTS_PATH,
                &[
                    ("x-metrilark-project", raw),
                    ("content-type", "application/xml"),
                ],
                415,
                "unsupported_media_type",
            )
            .await;
        }
    }
    let h = Harness::with(Resolved {
        ingest_paused_at: Some(now()),
        ..resolved(SourceClass::PublicBrowser)
    });
    for headers in [
        vec![("content-type", "application/json")],
        vec![
            ("content-type", "text/plain"),
            ("content-encoding", "identity"),
        ],
    ] {
        early_error(
            &h,
            &format!("{EVENTS_PATH}?pid={PUBLIC}"),
            &headers,
            415,
            "unsupported_media_type",
        )
        .await;
    }
}

#[tokio::test]
async fn content_type_accepts_rfc_tokens_quoted_values_and_optional_whitespace() {
    for content in [
        "application/json",
        "APPLICATION/JSON ; CHARSET = UTF-8",
        "application/json; charset=\"UTF-8\"",
        "application/json;\tcharset\t=\tutf-8\t",
        "application/json; charset=\"utf\\-8\"",
    ] {
        let h = Harness::new(SourceClass::PublicBrowser);
        let mut req = request(SourceClass::PublicBrowser, event().to_string());
        req.headers_mut()
            .insert("content-type", content.parse().expect("header"));
        assert_eq!(call(&h.router, req).await.0, 202, "{content}");
        let req = Request::builder()
            .method("POST")
            .uri(format!("{EVENTS_PATH}?pid={PUBLIC}"))
            .header(
                "content-type",
                content
                    .replace("application/json", "text/plain")
                    .replace("APPLICATION/JSON", "TEXT/PLAIN"),
            )
            .body(axum::body::Body::from(event().to_string()))
            .expect("request");
        assert_eq!(call(&h.router, req).await.0, 202, "{content}");
    }
}

#[tokio::test]
async fn content_type_rejects_duplicate_other_and_malformed_parameters_before_lookup() {
    let h = Harness::new(SourceClass::PublicBrowser);
    for content in [
        "application/json;charset=utf-8;charset=utf-8",
        "application/json;charset=\"UTF-8\";CHARSET=utf-8",
        "application/json;charset=ascii",
        "application/json;other=utf-8",
        "application/json;",
        "application/json;charset=",
        "application/json;charset=\"utf-8",
        "application/json;charset=utf-8\"",
        "application/json;charset=\"utf-8\"junk",
        "application/json;charset=\"utf-8\\\"",
        "application/json;charset=\"utf-8;\"",
        "application/json;charset=utf -8",
        "application/json;charset=(utf-8)",
        "application /json;charset=utf-8",
    ] {
        early_error(
            &h,
            EVENTS_PATH,
            &[("x-metrilark-project", PUBLIC), ("content-type", content)],
            415,
            "unsupported_media_type",
        )
        .await;
    }
    early_error(
        &h,
        EVENTS_PATH,
        &[
            ("x-metrilark-project", PUBLIC),
            ("content-type", "application/json"),
            ("content-type", "application/json"),
        ],
        415,
        "unsupported_media_type",
    )
    .await;
}
