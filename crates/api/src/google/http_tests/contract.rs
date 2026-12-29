//! Answers of the five Google operations against `api.openapi.yaml`. This suite
//! writes every answer it gets to the file named by `METRILARK_GOOGLE_ANSWERS`;
//! `scripts/ci/google_contract.py` checks each one against the contract's schema
//! and that no documented status is missing. The refusals below come before the
//! flow itself, so no other test of the suite needs them.
use super::{Browser, World, gmail, stranger};
use crate::http::{self, App};
use crate::passwords::tests::settings;
use axum::http::{HeaderMap, StatusCode};
use metrilark_storage::auth::PgAuth;
use serde_json::{Value, json};
use std::io::Write;

const OPERATIONS: [(&str, &str); 5] = [
    ("GET", "/api/auth/methods"),
    ("POST", "/api/auth/google/start"),
    ("POST", "/api/auth/google/complete"),
    ("GET", "/api/me/sign-in-methods"),
    ("DELETE", "/api/me/google"),
];

pub(super) fn record(
    method: &str,
    path: &str,
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
) {
    let Some(file) = std::env::var_os("METRILARK_GOOGLE_ANSWERS") else {
        return;
    };
    if !OPERATIONS.contains(&(method, path)) {
        return;
    }
    let headers: Vec<_> = headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.to_str().expect("header")))
        .collect();
    let answer = json!({
        "method": method,
        "path": path,
        "status": status.as_u16(),
        "headers": headers,
        "body": std::str::from_utf8(body).expect("utf8"),
    });
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .expect("answers file");
    writeln!(file, "{answer}").expect("answer");
}

/// The same API with a database nobody listens for.
fn without_database(world: &World) -> World {
    let mut settings = settings("cp_api");
    let closed = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("port");
    settings.port = closed.local_addr().expect("address").port();
    settings.acquire_timeout_ms = 200;
    let app = App {
        auth: PgAuth::new(&settings).expect("auth"),
        ..world.app.clone()
    };
    World {
        google: world.google.clone(),
        router: http::router(app.clone()).0,
        app,
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_malformed_body_is_refused_before_the_flow() {
    let world = World::new().await;
    let mut browser = Browser::default();
    let json = Some("application/json");
    let large = format!(r#"{{"code":"{}"}}"#, "x".repeat(16_384));
    for path in ["/api/auth/google/start", "/api/auth/google/complete"] {
        for (content_type, body, status, code) in [
            (json, "{", StatusCode::BAD_REQUEST, "invalid_payload"),
            (
                json,
                r#"{"intent":"other"}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation_failed",
            ),
            (
                json,
                large.as_str(),
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
            ),
            (
                Some("text/html"),
                "",
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
            ),
        ] {
            browser
                .send_bytes(&world, "POST", path, content_type, body.to_owned().into())
                .await
                .refused(status, code);
        }
    }
    browser
        .send_bytes(
            &world,
            "DELETE",
            "/api/me/google",
            Some("text/html"),
            vec![],
        )
        .await
        .refused(StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type");
    assert_eq!(world.google.requests(), 0);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn account_routes_need_a_session_and_every_route_a_database() {
    let world = World::new().await;
    let mut anonymous = Browser::default();
    let methods = anonymous.get(&world, "/api/auth/methods").await;
    assert_eq!(methods.expect(StatusCode::OK).body, json!({"google": true}));
    for (method, path) in [
        ("GET", "/api/me/sign-in-methods"),
        ("DELETE", "/api/me/google"),
    ] {
        anonymous
            .send(&world, method, path, None)
            .await
            .refused(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let mut member = Browser::sign_in(&world, &stranger(&gmail())).await;
    let cut_off = without_database(&world);
    for (method, path) in OPERATIONS {
        let body: Option<Value> = (method == "POST").then(|| json!({}));
        member
            .send(&cut_off, method, path, body)
            .await
            .refused(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
    }
    assert!(member.is_signed_in(&world).await);
}
