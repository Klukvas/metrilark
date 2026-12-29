//! HTTP admission against the disposable PostgreSQL fixture of auth_ci.py.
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
        panic!("organization admission must not write lifecycle copies")
    }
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
        query_ch: None,
        checkpoint_stream: "main".into(),
        report_queue: std::sync::Arc::new(crate::reports::ReportQueue::new()),
        downloads: crate::exports::download::Downloads::unused(),
        billing: Default::default(),
    }
}

fn seed(session: &RawToken) -> Vec<(String, String)> {
    let config = settings("postgres");
    let digest: String = session
        .session_digest()
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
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
            &format!("caller=nonmember-{label}@example.test"),
            "-v",
            &format!("owner=org-owner-{label}@example.test"),
            "-v",
            &format!("digest={digest}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("psql fixture client");
    // Only the fixture owner seeds rows; HTTP requests below use real cp_api grants.
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(
            br#"
BEGIN;
INSERT INTO public."user" (email,email_canonical) VALUES (:'caller',:'caller')
RETURNING id \gset caller_
INSERT INTO public."user" (email,email_canonical) VALUES (:'owner',:'owner')
RETURNING id \gset owner_
INSERT INTO public.auth_session
    (id_hash,user_id,idle_expires_at,absolute_expires_at,amr,device_label)
VALUES (decode(:'digest','hex'),:'caller_id',now()+interval '1 day',
        now()+interval '2 days',ARRAY['password'],'Firefox on Linux');
INSERT INTO public.organization
    (name,created_by,lifecycle_state,deletion_requested_at,fenced_at,deleted_at)
SELECT CASE WHEN state='deleted' THEN NULL ELSE 'Foreign org' END,
       :'owner_id'::uuid,state,
       CASE WHEN state<>'active' THEN now() END,
       CASE WHEN state<>'active' THEN now() END,
       CASE WHEN state='deleted' THEN now() END
FROM (VALUES ('active'),('deleting.fenced'),('deleted')) AS states(state)
RETURNING lifecycle_state,id;
INSERT INTO public.membership (organization_id,user_id,role)
SELECT id,:'owner_id'::uuid,'owner' FROM public.organization
WHERE created_by=:'owner_id'::uuid AND lifecycle_state<>'deleted';
-- The caller's own organization, as a viewer: the positive control.
WITH member AS (
    INSERT INTO public.organization (name,created_by) VALUES ('Member org',:'owner_id'::uuid)
    RETURNING id
), roles AS (
    INSERT INTO public.membership (organization_id,user_id,role)
    SELECT id,:'owner_id'::uuid,'owner' FROM member
    UNION ALL SELECT id,:'caller_id'::uuid,'viewer' FROM member
)
SELECT 'member',id FROM member;
-- Generate a valid UUIDv7 without ever assigning it to an organization.
WITH candidate AS MATERIALIZED (SELECT uuidv7() AS id)
SELECT 'missing',id FROM candidate
WHERE NOT EXISTS (SELECT 1 FROM public.organization WHERE organization.id=candidate.id);
COMMIT;
"#,
        )
        .expect("seed input");
    let output = child.wait_with_output().expect("seed");
    assert!(output.status.success(), "fixture insert failed");
    let rows: Vec<_> = String::from_utf8(output.stdout)
        .expect("fixture output")
        .lines()
        .map(|line| {
            let (state, id) = line.split_once('|').expect("state and UUID");
            let id = Uuid::parse_str(id).expect("UUID");
            assert_eq!(id.get_version_num(), 7, "fixture must use UUIDv7");
            (state.to_owned(), dto::typeid("org", id))
        })
        .collect();
    assert_eq!(
        rows.len(),
        5,
        "three foreign organizations, the caller's own and one unassigned UUIDv7"
    );
    rows
}

fn request(method: Method, path: &str, cookie: &str, csrf: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("cookie", cookie)
        .header("origin", "http://127.0.0.1")
        .header("x-csrf-token", csrf)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request")
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn organization_reads_and_writes_hide_nonmember_existence_through_dispatch() {
    let app = app();
    let session = RawToken::generate().expect("session token");
    let organizations = seed(&session);
    let cookie = format!("__Host-mlk_session={}", session.expose().expose_secret());
    let csrf = app
        .keys
        .csrf(&session.session_digest())
        .expose_secret()
        .to_owned();
    let (router, _) = http::router(app);
    // A real session must reach the router, rather than testing anonymous refusals.
    let current = router
        .clone()
        .oneshot(request(
            Method::GET,
            "/api/session",
            &cookie,
            &csrf,
            Value::Null,
        ))
        .await
        .expect("session response");
    assert_eq!(current.status(), StatusCode::OK);

    let (member, foreign): (Vec<_>, Vec<_>) = organizations
        .into_iter()
        .partition(|(state, _)| state == "member");
    let targets: Vec<_> = foreign
        .into_iter()
        .chain([("malformed".into(), "org_not-a-valid-typeid".into())])
        .collect();
    let (_, own) = member.first().expect("the caller's organization");
    member_is_never_refused_as_a_nonmember(&router, own, &cookie, &csrf).await;
    let mut baseline = None;
    // Every mounted organization operation, from the router's own table
    // (3-10 S8): a foreign, a deleting, a deleted, a missing and a
    // malformed organization all answer the same 403 `not_member`.
    for operation in organization_operations() {
        let method = Method::from_bytes(operation.verb.as_bytes()).expect("verb");
        let body = if method == Method::GET {
            Value::Null
        } else {
            json!({})
        };
        for (state, organization) in &targets {
            let path = concrete_path(operation.path, organization);
            let response = router
                .clone()
                .oneshot(request(method.clone(), &path, &cookie, &csrf, body.clone()))
                .await
                .expect("organization response");
            let name = operation.name;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{name}: {state}");
            let request_id = response.headers()["x-request-id"]
                .to_str()
                .expect("request id")
                .to_owned();
            Uuid::parse_str(&request_id).expect("UUID request id");
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.expect("body"))
                    .expect("error JSON");
            assert_eq!(body["code"], "not_member", "{name}: {state}");
            assert_eq!(body["message"], "Нет доступа к этой организации.");
            assert_eq!(body["request_id"], request_id);
            let normalized: Value = Value::Object(
                body.as_object()
                    .expect("error object")
                    .iter()
                    .filter(|(key, _)| key.as_str() != "request_id")
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            );
            if let Some(expected) = &baseline {
                assert_eq!(&normalized, expected, "{name}: {state}");
            } else {
                baseline = Some(normalized);
            }
        }
    }
}

/// The positive control of the walk (review m4): in the caller's own
/// organization no route answers `not_member`, so the 403s above come from
/// membership, not from a route that refuses everyone. The caller is a
/// viewer, so a write is refused by role before it runs.
async fn member_is_never_refused_as_a_nonmember(
    router: &axum::Router,
    organization: &str,
    cookie: &str,
    csrf: &str,
) {
    for operation in organization_operations() {
        let method = Method::from_bytes(operation.verb.as_bytes()).expect("verb");
        let body = if method == Method::GET {
            Value::Null
        } else {
            json!({})
        };
        let path = concrete_path(operation.path, organization);
        let response = router
            .clone()
            .oneshot(request(method, &path, cookie, csrf, body))
            .await
            .expect("member response");
        let status = response.status();
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await.expect("body"))
                .unwrap_or(Value::Null);
        assert_ne!(
            body["code"], "not_member",
            "{}: {status} {body}",
            operation.name
        );
    }
}

/// The mounted operations under `/api/v1/orgs/{org_id}`.
fn organization_operations() -> Vec<&'static http::Operation> {
    http::all_operations()
        .filter(|operation| operation.path.starts_with(ORGANIZATION_PREFIX))
        .collect()
}

const ORGANIZATION_PREFIX: &str = "/api/v1/orgs/{org_id}";

/// `template` with `organization` and well-formed values for every other
/// path parameter: admission answers before any of them is looked up.
pub(crate) fn concrete_path(template: &str, organization: &str) -> String {
    let id = |prefix: &str| dto::typeid(prefix, Uuid::new_v4());
    let values = [
        ("{org_id}", organization.to_owned()),
        ("{project_id}", id("prj")),
        ("{user_id}", id("usr")),
        ("{invitation_id}", id("inv")),
        ("{funnel_id}", id("fnl")),
        ("{goal_id}", id("goal")),
        ("{key_id}", id("key")),
        ("{token_id}", id("rtk")),
        ("{property_deletion_id}", id("pdl")),
        ("{checkout_id}", id("chk")),
        ("{export_id}", id("exp")),
        ("{environment}", "production".to_owned()),
        ("{dimension}", "path".to_owned()),
        ("{property_key}", "plan".to_owned()),
    ];
    let path = values
        .iter()
        .fold(template.to_owned(), |path, (name, value)| {
            path.replace(name, value)
        });
    assert!(
        !path.contains('{'),
        "{template}: a path parameter without a value"
    );
    path
}

/// The walk above covers exactly the organization-scoped rows of MATRIX:
/// a new organization route is walked by itself, and nothing is skipped.
#[test]
fn the_walk_covers_every_organization_scoped_matrix_row() {
    use metrilark_control::authz::MATRIX;
    let walked: std::collections::BTreeSet<&str> =
        organization_operations().iter().map(|o| o.name).collect();
    let scoped: std::collections::BTreeSet<&str> = MATRIX
        .iter()
        .filter(|row| row.org_scoped())
        .map(|row| row.operation)
        .collect();
    assert_eq!(walked, scoped);
    assert_eq!(
        walked.len(),
        organization_operations().len(),
        "no duplicates"
    );
    assert!(walked.contains("getPortfolioReport"));
    for operation in organization_operations() {
        concrete_path(operation.path, "org_x");
    }
}
