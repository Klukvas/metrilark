//! `Authorization: Bearer mlk_rt_…` over HTTP (ADR-0013): it opens exactly the
//! listed reads, and on any other route it changes nothing.

use super::{Caller, app, funnels_collection_path, psql_scalar, seed};
use crate::{authz::http_tests::concrete_path, bearer::READ_TOKEN_OPERATIONS, dto, http};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use metrilark_core::telemetry::{self, LogFormat};
use serde_json::{Value, json};
use std::{
    io::Write,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("logs").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Issued {
    id: String,
    secret: String,
}

fn uuid_of(prefix: &str, id: &str) -> String {
    dto::parse_id(prefix, id).expect("TypeID").to_string()
}

fn sql(statement: &str) -> String {
    psql_scalar(statement, "postgres")
}

fn builder(verb: &str, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(verb)
        .uri(path)
        .header(header::ORIGIN, "http://127.0.0.1")
        .header(header::CONTENT_TYPE, "application/json")
}

async fn send(router: &axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn get(router: &axum::Router, path: &str, secret: &str) -> (StatusCode, Value) {
    let request = builder("GET", path)
        .header(header::AUTHORIZATION, format!("Bearer {secret}"))
        .body(Body::empty())
        .expect("request");
    send(router, request).await
}

/// Issues a token as `caller` with a fresh step-up.
async fn issue(router: &axum::Router, org: &str, caller: &Caller) -> Issued {
    sql(&format!(
        "UPDATE public.auth_session s SET reauth_at=now() FROM public.membership m \
         WHERE m.user_id=s.user_id AND m.organization_id='{}'",
        uuid_of("org", org)
    ));
    let request = builder("POST", &format!("/api/v1/orgs/{org}/read-tokens"))
        .header(header::COOKIE, &caller.cookie)
        .header("x-csrf-token", &caller.csrf)
        .body(Body::from(json!({"name": "assistant"}).to_string()))
        .expect("request");
    let (status, body) = send(router, request).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    Issued {
        id: uuid_of("rtk", body["token"]["id"].as_str().expect("id")),
        secret: body["secret"].as_str().expect("secret").to_owned(),
    }
}

/// `operation`'s path in the fixture, with the query a report needs.
fn path_of(operation: &http::Operation, org: &str, project: &str) -> String {
    let template = operation
        .path
        .replace("{project_id}", project)
        .replace("{provider}", "fake")
        .replace("{session_id}", &dto::typeid("ses", uuid::Uuid::new_v4()));
    let query = match operation.name {
        "getRealtimeReport" | "listDimensions" => "?environment=production",
        "getTimeseriesReport" => {
            "?environment=production&from=2026-11-01&to=2026-11-10&metric=visitors"
        }
        name if name.ends_with("Report") => "?environment=production&from=2026-11-01&to=2026-11-10",
        _ => "",
    };
    format!("{}{query}", concrete_path(&template, org))
}

/// Walks every mounted route, so a new one is checked without being named.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_token_opens_exactly_the_listed_operations() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let token = issue(&router, &fixture.home_org, &fixture.viewer).await;
    let mut opened = Vec::new();
    for operation in http::all_operations() {
        let path = path_of(operation, &fixture.home_org, &fixture.project);
        let request = |bearer: bool| {
            let mut request = builder(operation.verb, &path);
            if bearer {
                request = request.header(header::AUTHORIZATION, format!("Bearer {}", token.secret));
            }
            let body = if operation.verb == "GET" { "" } else { "{}" };
            request.body(Body::from(body)).expect("request")
        };
        let (status, mut body) = send(&router, request(true)).await;
        if READ_TOKEN_OPERATIONS.contains(&operation.name) {
            // Admitted: what is left is the absent ClickHouse or funnel.
            let code = body["code"].as_str().unwrap_or_default();
            assert!(
                status == StatusCode::OK
                    || code == "temporarily_unavailable"
                    || (operation.name == "getFunnelReport" && code == "not_found"),
                "{}: {status} {body}",
                operation.name
            );
            opened.push(operation.name);
            continue;
        }
        let (plain_status, mut plain) = send(&router, request(false)).await;
        for answer in [&mut body, &mut plain] {
            answer
                .as_object_mut()
                .map(|fields| fields.remove("request_id"));
        }
        assert_eq!((status, body), (plain_status, plain), "{}", operation.name);
        if operation.authenticated {
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{}", operation.name);
        }
    }
    assert_eq!(opened.len(), READ_TOKEN_OPERATIONS.len());
    let used = format!(
        "SELECT last_used_at IS NOT NULL FROM public.api_read_token WHERE id='{}'",
        token.id
    );
    assert_eq!(sql(&used), "t");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn two_identities_and_dead_tokens_are_401() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let token = issue(&router, &fixture.home_org, &fixture.viewer).await;
    let projects = format!("/api/v1/orgs/{}/projects", fixture.home_org);
    assert_eq!(
        get(&router, &projects, &token.secret).await.0,
        StatusCode::OK
    );
    // On a listed read, on a session-only one, and on an anonymous route.
    for (verb, path) in [
        ("GET", projects.as_str()),
        ("GET", "/api/me"),
        ("POST", "/api/auth/recovery"),
    ] {
        let both = builder(verb, path)
            .header(header::AUTHORIZATION, format!("Bearer {}", token.secret))
            .header(header::COOKIE, &fixture.viewer.cookie)
            .header("x-csrf-token", &fixture.viewer.csrf)
            .body(Body::from(if verb == "GET" { "" } else { "{}" }))
            .expect("request");
        let (status, body) = send(&router, both).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(body["code"], "unauthorized", "{path}");
    }
    let unknown = format!("mlk_rt_{}2CZclj", "0".repeat(43));
    for secret in ["", "x", unknown.as_str(), &token.secret[..55]] {
        assert_eq!(
            get(&router, &projects, secret).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    let update = |set: &str| {
        sql(&format!(
            "UPDATE public.api_read_token SET {set} WHERE id='{}'",
            token.id
        ))
    };
    for (dead, alive) in [
        (
            "created_at=now()-interval '1 day',expires_at=now()",
            "expires_at=now()+interval '1 day'",
        ),
        (
            "revoked_at=now(),revoke_reason='user'",
            "revoked_at=NULL,revoke_reason=NULL",
        ),
    ] {
        update(dead);
        let (status, body) = get(&router, &projects, &token.secret).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{dead}");
        assert_eq!(body["code"], "unauthorized", "{dead}");
        update(alive);
        assert_eq!(
            get(&router, &projects, &token.secret).await.0,
            StatusCode::OK
        );
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_token_stays_in_its_organization_and_dies_with_the_membership() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let token = issue(&router, &fixture.home_org, &fixture.viewer).await;
    let (home, foreign) = (
        uuid_of("org", &fixture.home_org),
        uuid_of("org", &fixture.foreign_org),
    );
    let user = sql(&format!(
        "SELECT user_id FROM public.api_read_token WHERE id='{}'",
        token.id
    ));
    // The user joins the other organization; their token does not.
    sql(&format!(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ('{foreign}','{user}','admin')"
    ));
    for operation in http::all_operations() {
        if !READ_TOKEN_OPERATIONS.contains(&operation.name) {
            continue;
        }
        let path = path_of(operation, &fixture.foreign_org, &fixture.project);
        let (status, body) = get(&router, &path, &token.secret).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{}", operation.name);
        assert_eq!(body["code"], "not_member", "{}", operation.name);
    }
    sql(&format!(
        "DELETE FROM public.membership WHERE organization_id='{home}' AND user_id='{user}'"
    ));
    let funnels = funnels_collection_path(&fixture.home_org, &fixture.project);
    let (status, body) = get(&router, &funnels, &token.secret).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthorized");
}

/// Issue, use, misuse and revoke at the most verbose level.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn the_secret_reaches_no_log_and_no_later_answer() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let logs = Captured::default();
    let sink = logs.clone();
    let subscriber = telemetry::subscriber(LogFormat::Json, Some("trace"), move || sink.clone())
        .expect("subscriber");
    let list = format!("/api/v1/orgs/{}/read-tokens", fixture.home_org);
    let secret = async {
        let token = issue(&router, &fixture.home_org, &fixture.viewer).await;
        for path in ["projects", "read-tokens", "usage"] {
            let path = format!("/api/v1/orgs/{}/{path}", fixture.home_org);
            let (_, body) = get(&router, &path, &token.secret).await;
            assert!(!body.to_string().contains(&token.secret));
        }
        // A client that puts the token where it does not belong.
        let (_, body) = get(&router, &format!("/{}", token.secret), &token.secret).await;
        assert!(!body.to_string().contains(&token.secret));
        tracing::warn!(target: "metrilark_api::auth", code = %token.secret, error = %token.secret, "session touch failed");
        let request = builder("GET", &list)
            .header(header::COOKIE, &fixture.viewer.cookie)
            .body(Body::empty())
            .expect("request");
        let (status, body) = send(&router, request).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["items"].as_array().expect("items").len(), 1);
        assert!(!body.to_string().contains(&token.secret));
        token.secret
    }
    .with_subscriber(subscriber)
    .await;
    let output = String::from_utf8(logs.0.lock().expect("logs").clone()).expect("UTF-8");
    assert!(output.contains("session touch failed"), "the capture works");
    assert!(!output.contains(&secret[11..]), "the token is in the log");
}
