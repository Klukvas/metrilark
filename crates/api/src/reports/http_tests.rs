//! E1/E5 HTTP coverage for report routes against the auth_ci PostgreSQL fixture.
//!
//! Foreign org → 403; bad timezone/period → 422 with closed field codes;
//! overview/breakdown → 503 `temporarily_unavailable` when CH is absent;
//! listDimensions → 200 DimensionList (+ registry prop keys; held/deleted hidden);
//! excluded (via registry job) / held → 422 `filter_not_allowed`; viewer/admin
//! matrix for approve/deny; idempotent deny; deleted → 409 `invalid_state`.
use crate::{dto, http};
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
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
use serde_json::Value;
use std::{
    io::Write,
    process::{Command, Stdio},
    sync::Arc,
};
use tower::ServiceExt;
use uuid::Uuid;

mod breakdown_goal;
mod estimate;
mod filtered_budget;
mod foreign_tz_goal;
mod funnel;
mod overview;
mod overview_goal;
mod portfolio;
mod portfolio_live;
mod read_token;
mod realtime;
mod registry;
mod report_queue;
mod routes;
mod seeds;
mod timeseries;
mod timeseries_gaps;

use seeds::{
    Floor, create_funnel, exclude_via_registry_job, seed_floor, seed_full_period_gap,
    seed_raw_floor, seed_registry,
};

#[derive(Debug)]
struct UnusedCopy;
impl LifecycleCopy for UnusedCopy {
    fn put<'a>(&'a self, _: &'a str, _: Vec<u8>) -> PutFuture<'a> {
        panic!("report HTTP fixtures must not write lifecycle copies")
    }
}

struct Fixture {
    home_org: String,
    foreign_org: String,
    project: String,
    admin: Caller,
    viewer: Caller,
}

struct Caller {
    cookie: String,
    csrf: String,
}

fn settings(role: &str) -> PostgresSettings {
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

fn app() -> http::App {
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
        // Absent CH → overview/breakdown must 503 after validation (E1 stub).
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

fn seed(app: &http::App) -> Fixture {
    let owner_session = RawToken::generate().expect("owner session");
    let admin_session = RawToken::generate().expect("admin session");
    let viewer_session = RawToken::generate().expect("viewer session");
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
            &format!("owner=report-owner-{label}@example.test"),
            "-v",
            &format!("admin=report-admin-{label}@example.test"),
            "-v",
            &format!("viewer=report-viewer-{label}@example.test"),
            "-v",
            &format!("owner_digest={}", digest_hex(&owner_session)),
            "-v",
            &format!("admin_digest={}", digest_hex(&admin_session)),
            "-v",
            &format!("viewer_digest={}", digest_hex(&viewer_session)),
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
INSERT INTO public."user" (email,email_canonical) VALUES (:'viewer',:'viewer')
RETURNING id \gset viewer_
INSERT INTO public.auth_session
    (id_hash,user_id,idle_expires_at,absolute_expires_at,amr,device_label)
VALUES
    (decode(:'owner_digest','hex'),:'owner_id',now()+interval '1 day',now()+interval '2 days',ARRAY['password'],'Firefox on Linux'),
    (decode(:'admin_digest','hex'),:'admin_id',now()+interval '1 day',now()+interval '2 days',ARRAY['password'],'Firefox on Linux'),
    (decode(:'viewer_digest','hex'),:'viewer_id',now()+interval '1 day',now()+interval '2 days',ARRAY['password'],'Firefox on Linux');
INSERT INTO public.organization (name,created_by)
VALUES ('Report home',:'owner_id')
RETURNING id \gset home_
INSERT INTO public.organization (name,created_by)
VALUES ('Report foreign',:'owner_id')
RETURNING id \gset foreign_
INSERT INTO public.membership (organization_id,user_id,role) VALUES
    (:'home_id',:'owner_id','owner'),
    (:'home_id',:'admin_id','admin'),
    (:'home_id',:'viewer_id','viewer'),
    (:'foreign_id',:'owner_id','owner');
INSERT INTO public.project (organization_id,name,timezone)
VALUES (:'home_id','Report site','Etc/UTC')
RETURNING id \gset project_
INSERT INTO public.project_settings (project_id) VALUES (:'project_id');
INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES
    (:'project_id','production',true),
    (:'project_id','staging',false);
SELECT 'home|' || :'home_id'::text;
SELECT 'foreign|' || :'foreign_id'::text;
SELECT 'project|' || :'project_id'::text;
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
    for line in String::from_utf8(output.stdout)
        .expect("fixture output")
        .lines()
    {
        let (kind, id) = line.split_once('|').expect("kind|uuid");
        let id = Uuid::parse_str(id).expect("UUID");
        assert_eq!(id.get_version_num(), 7, "fixture must use UUIDv7");
        match kind {
            "home" => home_org = Some(dto::typeid("org", id)),
            "foreign" => foreign_org = Some(dto::typeid("org", id)),
            "project" => project = Some(dto::typeid("prj", id)),
            other => panic!("unexpected fixture row {other}"),
        }
    }
    Fixture {
        home_org: home_org.expect("home org"),
        foreign_org: foreign_org.expect("foreign org"),
        project: project.expect("project"),
        admin: caller(app, &admin_session),
        viewer: caller(app, &viewer_session),
    }
}

fn request(method: Method, path: &str, caller: &Caller) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("cookie", &caller.cookie)
        .header("origin", "http://127.0.0.1")
        .header("x-csrf-token", &caller.csrf)
        .header("content-type", "application/json")
        .body(Body::empty())
        .expect("request")
}

async fn json_response(
    router: &axum::Router,
    method: Method,
    path: &str,
    caller: &Caller,
) -> (StatusCode, Value, Option<String>) {
    let response = router
        .clone()
        .oneshot(request(method, path, caller))
        .await
        .expect("response");
    let status = response.status();
    let retry = response
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().expect("retry").to_owned());
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await.expect("body"))
            .expect("JSON");
    (status, body, retry)
}

fn assert_field(body: &Value, path: &str, code: &str) {
    assert_eq!(body["code"], "validation_failed", "{body}");
    let fields = body["details"]["fields"]
        .as_array()
        .expect("details.fields");
    assert!(
        fields
            .iter()
            .any(|f| f["path"] == path && f["code"] == code),
        "expected {path}={code} in {fields:?}"
    );
}

fn dimensions_path(org: &str, project: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/dimensions?environment=production")
}

fn goals_path(org: &str, project: &str, query: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/reports/goals?{query}")
}

fn funnel_report_path(org: &str, project: &str, funnel: &str, query: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/reports/funnels/{funnel}?{query}")
}

fn funnels_collection_path(org: &str, project: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/funnels")
}

fn overview_path(org: &str, project: &str, query: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/reports/overview?{query}")
}

fn breakdown_path(org: &str, project: &str, dimension: &str, query: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/reports/breakdown/{dimension}?{query}")
}

fn approve_path(org: &str, project: &str) -> String {
    property_action_path(org, project, "plan", "approve")
}

fn deny_path(org: &str, project: &str) -> String {
    property_action_path(org, project, "plan", "deny")
}

fn property_action_path(org: &str, project: &str, key: &str, action: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/properties/{key}/{action}")
}

fn valid_period_query() -> &'static str {
    "environment=production&from=2026-11-01&to=2026-11-10"
}

fn psql_scalar(sql: &str, role: &str) -> String {
    let config = settings(role);
    let output = Command::new("psql")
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
            "-c",
            sql,
        ])
        .output()
        .expect("psql scalar");
    assert!(
        output.status.success(),
        "psql scalar failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

fn try_live_query_ch() -> Option<metrilark_storage::clickhouse::AnalyticsHttp> {
    // Prefer explicit compose URL; auth_ci may leave METRILARK__CLICKHOUSE_QUERY__URL
    // unset or pointed at :1 — then skip without failing the suite.
    let url = std::env::var("METRILARK__CLICKHOUSE_QUERY__URL").ok()?;
    if url.contains("127.0.0.1:1") || url.contains("localhost:1") {
        return None;
    }
    let settings = metrilark_core::config::Settings::load().ok()?;
    let client = metrilark_storage::clickhouse::client_with_timeouts_named(
        &settings.clickhouse_query,
        "clickhouse_query",
        None,
    )
    .ok()?;
    Some(client)
}

fn app_with_optional_live_ch() -> (http::App, bool) {
    let mut app = app();
    if let Some(client) = try_live_query_ch() {
        app.query_ch = Some(client);
        (app, true)
    } else {
        (app, false)
    }
}

fn assert_filter_not_allowed(body: &Value, path: &str) {
    assert_eq!(body["code"], "filter_not_allowed", "{body}");
    let fields = body["details"]["fields"]
        .as_array()
        .expect("details.fields");
    assert!(
        fields
            .iter()
            .any(|f| f["path"] == path && f["code"] == "not_allowed"),
        "expected {path}=not_allowed in {fields:?}"
    );
}

/// Minimal query-string escape for test filter values (no extra crate).
fn urlencoding_lite(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
