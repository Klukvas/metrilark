//! E2 HTTP coverage for 3-05 S2 goals/funnels CRUD and report stubs.
use crate::{dto, http};
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::{
    AuthRateLimiter, DeviceLabels, ExposeSecret, PasswordEngine, PasswordPepper, RawToken,
    SessionKeys,
};
use metrilark_storage::{
    auth::PgAuth,
    lifecycle_copy::{LifecycleCopy, PutFuture},
};
use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
    sync::Arc,
};
use tower::ServiceExt;
use uuid::Uuid;

#[derive(Debug)]
struct UnusedCopy;
impl LifecycleCopy for UnusedCopy {
    fn put<'a>(&'a self, _: &'a str, _: Vec<u8>) -> PutFuture<'a> {
        panic!("goals HTTP fixtures must not write lifecycle copies")
    }
}

pub(super) struct Fixture {
    pub(super) home_org: String,
    pub(super) foreign_org: String,
    pub(super) project: String,
    pub(super) project_b: String,
    pub(super) admin: Caller,
}

pub(super) struct Caller {
    cookie: String,
    csrf: String,
}

pub(super) fn settings(role: &str) -> PostgresSettings {
    PostgresSettings {
        host: "127.0.0.1".into(),
        port: std::env::var("METRILARK_AUTH_TEST_PG_PORT")
            .expect("dedicated PG port")
            .parse()
            .expect("port"),
        user: role.into(),
        database: std::env::var("METRILARK_AUTH_TEST_PG_DATABASE").unwrap_or("metrilark".into()),
        max_connections: 4,
        acquire_timeout_ms: 5000,
        password: Some("fixture-only-unused-trust-password".into()),
        password_file: None,
    }
}

pub(super) fn app() -> http::App {
    let auth = PgAuth::new(&settings("cp_api")).expect("auth");
    let keys = Arc::new(
        SessionKeys::new(
            1,
            "fixture-master-key-32-characters-minimum".into(),
            None,
            "fixture-suppression-key-32-characters".into(),
        )
        .expect("keys"),
    );
    http::App {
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
        .expect("passwords"),
        rates: Arc::new(AuthRateLimiter::new().expect("rates")),
        login_failures: Arc::new(crate::passwords::failures::FailureWrites::new()),
        recovery_writes: Arc::new(crate::passwords::failures::FailureWrites::recovery()),
        registration_writes: Arc::new(crate::passwords::failures::FailureWrites::registration()),
        devices: Arc::new(DeviceLabels::new().expect("devices")),
        google: None,
        origin: "http://127.0.0.1".into(),
        trusted_proxies: vec![],
        query_ch: None,
        checkpoint_stream: "main".into(),
        report_queue: std::sync::Arc::new(crate::reports::ReportQueue::new()),
        downloads: crate::exports::download::Downloads::unused(),
        billing: Default::default(),
    }
}

fn digest_hex(session: &RawToken) -> String {
    session
        .session_digest()
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn caller(app: &http::App, session: &RawToken) -> Caller {
    Caller {
        cookie: format!("__Host-mlk_session={}", session.expose().expose_secret()),
        csrf: app
            .keys
            .csrf(&session.session_digest())
            .expose_secret()
            .to_owned(),
    }
}

pub(super) fn seed(app: &http::App) -> Fixture {
    let owner_session = RawToken::generate().expect("owner session");
    let admin_session = RawToken::generate().expect("admin session");
    let config = settings("postgres");
    let label = Uuid::new_v4().simple().to_string();
    let mut child = Command::new("psql")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .args([
            "-X",
            "-qAt",
            "-h",
            &config.host,
            "-p",
            &config.port.to_string(),
            "-U",
            &config.user,
            "-d",
            &config.database,
            "-v",
            "ON_ERROR_STOP=1",
            "-v",
            &format!("owner=goals-owner-{label}@example.test"),
            "-v",
            &format!("admin=goals-admin-{label}@example.test"),
            "-v",
            &format!("owner_digest={}", digest_hex(&owner_session)),
            "-v",
            &format!("admin_digest={}", digest_hex(&admin_session)),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("psql fixture client");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(
            br#"
BEGIN;
INSERT INTO public."user" (email,email_canonical) VALUES (:'owner',:'owner')
RETURNING id \gset owner_
INSERT INTO public."user" (email,email_canonical) VALUES (:'admin',:'admin')
RETURNING id \gset admin_
INSERT INTO public.auth_session
    (id_hash,user_id,idle_expires_at,absolute_expires_at,amr,device_label)
VALUES
    (decode(:'owner_digest','hex'),:'owner_id',now()+interval '1 day',now()+interval '2 days',ARRAY['password'],'Firefox on Linux'),
    (decode(:'admin_digest','hex'),:'admin_id',now()+interval '1 day',now()+interval '2 days',ARRAY['password'],'Firefox on Linux');
INSERT INTO public.organization (name,created_by)
VALUES ('Goals home',:'owner_id')
RETURNING id \gset home_
INSERT INTO public.organization (name,created_by)
VALUES ('Goals foreign',:'owner_id')
RETURNING id \gset foreign_
INSERT INTO public.membership (organization_id,user_id,role) VALUES
    (:'home_id',:'owner_id','owner'),
    (:'home_id',:'admin_id','admin'),
    (:'foreign_id',:'owner_id','owner');
INSERT INTO public.project (organization_id,name,timezone)
VALUES (:'home_id','Goals site','Etc/UTC')
RETURNING id \gset project_
INSERT INTO public.project (organization_id,name,timezone)
VALUES (:'home_id','Goals site B','Etc/UTC')
RETURNING id \gset projectb_
INSERT INTO public.project_settings (project_id) VALUES (:'project_id'), (:'projectb_id');
INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES
    (:'project_id','production',true),
    (:'project_id','staging',false),
    (:'projectb_id','production',true),
    (:'projectb_id','staging',false);
SELECT 'home|' || :'home_id'::text;
SELECT 'foreign|' || :'foreign_id'::text;
SELECT 'project|' || :'project_id'::text;
SELECT 'projectb|' || :'projectb_id'::text;
COMMIT;
"#,
        )
        .expect("seed input");
    let output = child.wait_with_output().expect("seed");
    assert!(
        output.status.success(),
        "fixture insert failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut home_org = None;
    let mut foreign_org = None;
    let mut project = None;
    let mut project_b = None;
    for line in String::from_utf8(output.stdout)
        .expect("fixture output")
        .lines()
    {
        let (kind, id) = line.split_once('|').expect("kind|uuid");
        let id = Uuid::parse_str(id).expect("UUID");
        match kind {
            "home" => home_org = Some(dto::typeid("org", id)),
            "foreign" => foreign_org = Some(dto::typeid("org", id)),
            "project" => project = Some(dto::typeid("prj", id)),
            "projectb" => project_b = Some(dto::typeid("prj", id)),
            other => panic!("unexpected fixture row {other}"),
        }
    }
    Fixture {
        home_org: home_org.expect("home org"),
        foreign_org: foreign_org.expect("foreign org"),
        project: project.expect("project"),
        project_b: project_b.expect("project b"),
        admin: caller(app, &admin_session),
    }
}

fn request(method: Method, path: &str, caller: &Caller, body: Option<Value>) -> Request<Body> {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header("cookie", &caller.cookie)
        .header("origin", "http://127.0.0.1")
        .header("x-csrf-token", &caller.csrf)
        .header("content-type", "application/json");
    let body = body
        .map(|v| Body::from(serde_json::to_vec(&v).expect("json")))
        .unwrap_or_else(Body::empty);
    builder.body(body).expect("request")
}

pub(super) async fn call(
    router: &axum::Router,
    method: Method,
    path: &str,
    caller: &Caller,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(request(method, path, caller, body))
        .await
        .expect("response");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("JSON")
    };
    (status, body)
}

pub(super) fn goals_path(org: &str, project: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/goals")
}
pub(super) fn goal_path(org: &str, project: &str, goal: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/goals/{goal}")
}
pub(super) fn funnels_path(org: &str, project: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/funnels")
}
pub(super) fn funnel_path(org: &str, project: &str, funnel: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/funnels/{funnel}")
}
fn project_path(org: &str, project: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}")
}
fn goals_report(org: &str, project: &str) -> String {
    format!(
        "/api/v1/orgs/{org}/projects/{project}/reports/goals?environment=production&from=2026-11-01&to=2026-11-10"
    )
}
fn funnel_report(org: &str, project: &str, funnel: &str) -> String {
    format!(
        "/api/v1/orgs/{org}/projects/{project}/reports/funnels/{funnel}?environment=production&from=2026-11-01&to=2026-11-10"
    )
}

fn assert_field(body: &Value, path: &str, code: &str) {
    assert_eq!(body["code"], "validation_failed", "{body}");
    let fields = body["details"]["fields"].as_array().expect("fields");
    assert!(
        fields
            .iter()
            .any(|f| f["path"] == path && f["code"] == code),
        "expected {path}={code} in {fields:?}"
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn goals_funnels_crud_and_primary_goal_rules() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let org = &fixture.home_org;
    let project = &fixture.project;

    let (status, body) = call(
        &router,
        Method::POST,
        &goals_path(org, project),
        &fixture.admin,
        Some(json!({"name":"Signup","match":{"type":"event","name":"signup"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let goal_id = body["id"].as_str().expect("goal id").to_owned();

    let (status, body) = call(
        &router,
        Method::POST,
        &goals_path(org, project),
        &fixture.admin,
        Some(json!({"name":"Signup again","match":{"type":"event","name":"signup"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "already_exists");

    let (status, body) = call(
        &router,
        Method::PATCH,
        &goal_path(org, project, &goal_id),
        &fixture.admin,
        Some(json!({"name":"Signup v2"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "Signup v2");

    let (status, body) = call(
        &router,
        Method::GET,
        &goals_path(org, project),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"].as_array().expect("items").len(), 1);

    let (status, body) = call(
        &router,
        Method::POST,
        &funnels_path(org, project),
        &fixture.admin,
        Some(json!({
            "name":"Checkout",
            "steps":[
                {"type":"pageview","path":"/a"},
                {"type":"pageview","path":"/b"}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let funnel_id = body["id"].as_str().expect("funnel id").to_owned();
    assert_eq!(body["window"], "visit");

    let (status, body) = call(
        &router,
        Method::POST,
        &funnels_path(org, project),
        &fixture.admin,
        Some(json!({
            "name":"Server funnel",
            "steps":[
                {"type":"pageview","path":"/a"},
                {"type":"event","name":"pay","source_class":"trusted_server"}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_field(&body, "/steps/1/source_class", "invalid_format");

    let (status, _) = call(
        &router,
        Method::DELETE,
        &funnel_path(org, project, &funnel_id),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // primary_goal: foreign project goal → 422 not_found
    let (status, body) = call(
        &router,
        Method::POST,
        &goals_path(org, &fixture.project_b),
        &fixture.admin,
        Some(json!({"name":"Other","match":{"type":"event","name":"other"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let foreign_goal = body["id"].as_str().expect("id").to_owned();
    let (status, body) = call(
        &router,
        Method::PATCH,
        &project_path(org, project),
        &fixture.admin,
        Some(json!({"primary_goal_id": foreign_goal})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_field(&body, "/primary_goal_id", "not_found");

    // server goal as primary → 422 no_visitor_identity
    let (status, body) = call(
        &router,
        Method::POST,
        &goals_path(org, project),
        &fixture.admin,
        Some(json!({
            "name":"Server signup",
            "match":{"type":"event","name":"server_signup","source_class":"trusted_server"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let server_goal = body["id"].as_str().expect("id").to_owned();
    let (status, body) = call(
        &router,
        Method::PATCH,
        &project_path(org, project),
        &fixture.admin,
        Some(json!({"primary_goal_id": server_goal})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_field(&body, "/primary_goal_id", "no_visitor_identity");

    // browser primary ok + view returns it
    let (status, body) = call(
        &router,
        Method::PATCH,
        &project_path(org, project),
        &fixture.admin,
        Some(json!({"primary_goal_id": goal_id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["primary_goal_id"], goal_id);

    let (status, _) = call(
        &router,
        Method::DELETE,
        &goal_path(org, project, &goal_id),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, body) = call(
        &router,
        Method::GET,
        &project_path(org, project),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["primary_goal_id"].is_null(), "{body}");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn goals_foreign_org_is_not_member() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let (status, body) = call(
        &router,
        Method::GET,
        &goals_path(&fixture.foreign_org, &fixture.project),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "not_member");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn goals_report_503_without_ch_funnel_still_stub_503() {
    // Goals (S3): real handler — 503 only when ClickHouse is unavailable in the fixture.
    // Funnel (S4): still stub 503 after period validation.
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let org = &fixture.home_org;
    let project = &fixture.project;

    let (status, body) = call(
        &router,
        Method::GET,
        &goals_report(org, project),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "temporarily_unavailable");

    let (status, body) = call(
        &router,
        Method::POST,
        &funnels_path(org, project),
        &fixture.admin,
        Some(json!({
            "name":"Report funnel",
            "steps":[
                {"type":"pageview","path":"/a"},
                {"type":"pageview","path":"/b"}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let funnel_id = body["id"].as_str().expect("funnel id").to_owned();
    let (status, body) = call(
        &router,
        Method::GET,
        &funnel_report(org, project, &funnel_id),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "temporarily_unavailable");

    let (status, body) = call(
        &router,
        Method::GET,
        &format!(
            "/api/v1/orgs/{org}/projects/{project}/reports/goals?environment=production&from=2026-12-01&to=2026-11-01"
        ),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "validation_failed");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn goals_limit_exceeded_at_one_hundred() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let org = &fixture.home_org;
    let project = &fixture.project;
    for i in 0..100 {
        let (status, body) = call(
            &router,
            Method::POST,
            &goals_path(org, project),
            &fixture.admin,
            Some(
                json!({"name": format!("G{i}"), "match":{"type":"event","name": format!("e_{i}")}}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "i={i} {body}");
    }
    let (status, body) = call(
        &router,
        Method::POST,
        &goals_path(org, project),
        &fixture.admin,
        Some(json!({"name":"overflow","match":{"type":"event","name":"overflow"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "limit_exceeded");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn cross_project_goal_funnel_idor_and_foreign_funnel_report() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let org = &fixture.home_org;
    let project = &fixture.project;
    let other = &fixture.project_b;

    let (status, body) = call(
        &router,
        Method::POST,
        &goals_path(org, other),
        &fixture.admin,
        Some(json!({"name":"Other goal","match":{"type":"event","name":"other_goal"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let foreign_goal = body["id"].as_str().expect("goal id").to_owned();

    let (status, body) = call(
        &router,
        Method::POST,
        &funnels_path(org, other),
        &fixture.admin,
        Some(json!({
            "name":"Other funnel",
            "steps":[
                {"type":"pageview","path":"/x"},
                {"type":"pageview","path":"/y"}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let foreign_funnel = body["id"].as_str().expect("funnel id").to_owned();

    // Goal of another project in the same org: update/delete → 404 (no getGoal in OpenAPI).
    let (status, body) = call(
        &router,
        Method::PATCH,
        &goal_path(org, project, &foreign_goal),
        &fixture.admin,
        Some(json!({"name":"stolen"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");

    let (status, body) = call(
        &router,
        Method::DELETE,
        &goal_path(org, project, &foreign_goal),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");

    // Funnel of another project: get/update/delete → 404.
    let (status, body) = call(
        &router,
        Method::GET,
        &funnel_path(org, project, &foreign_funnel),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");

    let (status, body) = call(
        &router,
        Method::PATCH,
        &funnel_path(org, project, &foreign_funnel),
        &fixture.admin,
        Some(json!({"name":"stolen"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");

    let (status, body) = call(
        &router,
        Method::DELETE,
        &funnel_path(org, project, &foreign_funnel),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");

    // getFunnelReport with foreign funnel_id → 404 (not 503).
    let (status, body) = call(
        &router,
        Method::GET,
        &funnel_report(org, project, &foreign_funnel),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn funnels_limit_exceeded_at_fifty() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let org = &fixture.home_org;
    let project = &fixture.project;
    for i in 0..50 {
        let (status, body) = call(
            &router,
            Method::POST,
            &funnels_path(org, project),
            &fixture.admin,
            Some(json!({
                "name": format!("F{i}"),
                "steps":[
                    {"type":"pageview","path": format!("/a{i}")},
                    {"type":"pageview","path": format!("/b{i}")}
                ]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "i={i} {body}");
    }
    let (status, body) = call(
        &router,
        Method::POST,
        &funnels_path(org, project),
        &fixture.admin,
        Some(json!({
            "name":"overflow",
            "steps":[
                {"type":"pageview","path":"/overflow-a"},
                {"type":"pageview","path":"/overflow-b"}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "limit_exceeded");
}
