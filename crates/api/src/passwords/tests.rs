//! Uses the same explicit disposable PostgreSQL fixture as storage auth tests.
use crate::http::{self, App};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use metrilark_core::{
    config::PostgresSettings,
    telemetry::{self, LogFormat},
};
use metrilark_identity::{
    AuthRateLimiter, DeviceLabels, EmailForms, ExposeSecret, PasswordEngine, PasswordError,
    PasswordPepper, SecretString, SessionKeys,
};
use metrilark_storage::{
    auth::PgAuth,
    lifecycle_copy::{LifecycleCopy, PutFuture},
};
use std::{
    io::Write,
    net::SocketAddr,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;

#[derive(Debug)]
struct UnusedCopy;
impl LifecycleCopy for UnusedCopy {
    fn put<'a>(&'a self, _: &'a str, _: Vec<u8>) -> PutFuture<'a> {
        panic!("login must not write lifecycle copies")
    }
}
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
pub(crate) fn settings(role: &str) -> PostgresSettings {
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
pub(crate) fn seed(email: &str, phc: &str) {
    // psql variables quote fixture values as SQL literals; never interpolate SQL.
    let config = settings("postgres");
    let mut child = Command::new("psql")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .args([
            "-X",
            "-q",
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
            &format!("email={email}"),
            "-v",
            &format!("phc={phc}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("psql fixture client");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(
            br#"
WITH owner AS (
    INSERT INTO public."user" (email, email_canonical) VALUES (:'email', :'email') RETURNING id
)
INSERT INTO public.authenticator (user_id, kind, secret, pepper_kid)
SELECT id, 'password', :'phc', 1 FROM owner;
"#,
        )
        .expect("seed input");
    assert!(
        child.wait_with_output().expect("seed").status.success(),
        "fixture insert failed"
    );
}
pub(crate) fn engine(kid: u32, previous: Vec<PasswordPepper>) -> PasswordEngine {
    PasswordEngine::new(
        PasswordPepper {
            kid,
            secret: "fixture-pepper-key-32-characters-minimum".into(),
        },
        previous,
    )
    .expect("engine")
}
pub(super) fn request(path: &str, body: serde_json::Value) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("origin", "http://127.0.0.1")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    request.extensions_mut().insert(ConnectInfo(
        "127.0.0.1:12345".parse::<SocketAddr>().expect("ip"),
    ));
    request
}

async fn exercise(router: Router, email: &EmailForms, password: &SecretString, logs: &Captured) {
    let invalid = router
        .clone()
        .oneshot(request(
            "/api/auth/login",
            serde_json::json!({"email": email.canonical(), "password": "incorrect password"}),
        ))
        .await
        .expect("invalid response");
    assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
    assert!(
        !String::from_utf8_lossy(&logs.0.lock().expect("logs"))
            .contains("auth_password_rehash_failed")
    );
    let response = router
        .clone()
        .oneshot(request(
            "/api/auth/login",
            serde_json::json!({"email": email.canonical(), "password": password.expose_secret()}),
        ))
        .await
        .expect("login response");
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .expect("cookie")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned();
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.expect("body"))
            .expect("session");
    let mut reauth = request(
        "/api/auth/reauth",
        serde_json::json!({"password": password.expose_secret()}),
    );
    reauth
        .headers_mut()
        .insert("cookie", cookie.parse().expect("cookie"));
    reauth.headers_mut().insert(
        "x-csrf-token",
        body["csrf_token"]
            .as_str()
            .expect("csrf")
            .parse()
            .expect("header"),
    );
    assert_eq!(
        router
            .oneshot(reauth)
            .await
            .expect("reauth response")
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn login_and_reauth_succeed_and_log_only_a_code_when_rehash_fails() {
    // The shared PostgreSQL harness applies migrations before either API test.
    let email = EmailForms::parse(&format!(
        "rehash-{}@example.test",
        uuid::Uuid::new_v4().simple()
    ))
    .expect("email");
    let password = SecretString::from("violet copper nebula 91!");
    let stored = engine(1, vec![])
        .hash_new(&password, &email)
        .await
        .expect("old hash");
    seed(email.canonical(), stored.phc.expose_secret());
    let passwords = engine(
        2,
        vec![PasswordPepper {
            kid: 1,
            secret: "fixture-pepper-key-32-characters-minimum".into(),
        }],
    );
    let app = app(passwords);
    for error in [PasswordError::Busy, PasswordError::HashFailure] {
        let app = App {
            passwords: app.passwords.clone().with_rehash_failure(error),
            ..app.clone()
        };
        let (router, _) = http::router(app.clone());
        let logs = Captured::default();
        let sink = logs.clone();
        let subscriber = telemetry::subscriber(LogFormat::Json, Some("info"), move || sink.clone())
            .expect("subscriber");
        exercise(router, &email, &password, &logs)
            .with_subscriber(subscriber)
            .await;
        let output = String::from_utf8(logs.0.lock().expect("logs").clone()).expect("UTF8");
        let failures: Vec<serde_json::Value> = output
            .lines()
            .map(|line| serde_json::from_str(line).expect("JSON log"))
            .filter(|line: &serde_json::Value| line["code"] == "auth_password_rehash_failed")
            .collect();
        assert_eq!(
            failures.len(),
            2,
            "one warning for login and one for reauth"
        );
        for event in failures {
            assert_eq!(event["level"], "WARN");
            assert!(event.get("error").is_none());
        }
        for secret in [
            email.canonical(),
            password.expose_secret(),
            stored.phc.expose_secret(),
        ] {
            assert!(!output.contains(secret), "credential data leaked");
        }
        let candidate = app
            .auth
            .password_candidate(&email)
            .await
            .expect("candidate")
            .expect("password");
        assert_eq!(candidate.password.pepper_kid, 1);
        assert!(
            candidate.password.phc.expose_secret() == stored.phc.expose_secret(),
            "old credential remains usable"
        );
    }
}

pub(crate) fn app(passwords: PasswordEngine) -> App {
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
    App {
        tenancy: auth.tenancy(keys.clone()),
        auth,
        keys,
        plan: Arc::new(metrilark_control::plan::StubPlan),
        copy: Arc::new(UnusedCopy),
        passwords,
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

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles"]
async fn invalid_confirm_tokens_never_call_argon2_or_rate_limit_a_shared_ip() {
    let app = app(engine(1, vec![]));
    let (router, _) = http::router(app.clone());
    let calls = app.passwords.new_hash_calls();
    let token = metrilark_identity::RawToken::generate().unwrap();
    for path in [
        "/api/auth/register/confirm",
        "/api/auth/recovery/confirm",
        "/api/auth/email/confirm",
    ] {
        for _ in 0..25 {
            let mut body = serde_json::json!({"token": token.expose().expose_secret()});
            if path != "/api/auth/email/confirm" {
                body["password"] = serde_json::json!("violet copper nebula 91!");
            }
            let response = router.clone().oneshot(request(path, body)).await.unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNPROCESSABLE_ENTITY,
                "{path}"
            );
            let body: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap())
                    .unwrap();
            assert_eq!(body["code"], "token_invalid");
        }
    }
    assert_eq!(
        app.passwords.new_hash_calls(),
        calls,
        "invalid tokens must not enter Argon2"
    );
    // Positive control: the observer must see a real new-password hash.
    app.passwords
        .hash_new(
            &SecretString::from("violet copper nebula 91!"),
            &EmailForms::parse("positive-control@example.test").expect("fixture email"),
        )
        .await
        .expect("positive hash control");
    assert_eq!(app.passwords.new_hash_calls(), calls + 1);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn login_rotates_only_the_presented_same_user_cookie_through_dispatch() {
    async fn login(
        router: &Router,
        email: &EmailForms,
        password: &str,
        session: Option<&(String, String)>,
    ) -> (StatusCode, Option<(String, String)>) {
        let mut input = request(
            "/api/auth/login",
            serde_json::json!({"email": email.canonical(), "password": password}),
        );
        if let Some((cookie, csrf)) = session {
            input
                .headers_mut()
                .insert("cookie", cookie.parse().expect("cookie"));
            input
                .headers_mut()
                .insert("x-csrf-token", csrf.parse().expect("csrf"));
        }
        let response = router.clone().oneshot(input).await.expect("login response");
        let status = response.status();
        if status != StatusCode::OK {
            return (status, None);
        }
        let cookie = response.headers()["set-cookie"]
            .to_str()
            .expect("cookie")
            .split(';')
            .next()
            .expect("cookie pair")
            .to_owned();
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.expect("body"))
                .expect("session response");
        (
            status,
            Some((
                cookie,
                body["csrf_token"].as_str().expect("csrf").to_owned(),
            )),
        )
    }
    async fn current(router: &Router, session: &(String, String)) -> StatusCode {
        let request = Request::builder()
            .uri("/api/session")
            .header("cookie", &session.0)
            .body(Body::empty())
            .expect("session request");
        router
            .clone()
            .oneshot(request)
            .await
            .expect("session response")
            .status()
    }
    let emails = [0, 1].map(|_| {
        EmailForms::parse(&format!(
            "rotation-{}@example.test",
            uuid::Uuid::new_v4().simple()
        ))
        .expect("email")
    });
    let password = SecretString::from("violet copper nebula 91!");
    let passwords = engine(1, vec![]);
    let stored = passwords
        .hash_new(&password, &emails[0])
        .await
        .expect("hash");
    for email in &emails {
        seed(email.canonical(), stored.phc.expose_secret());
    }
    let (router, _) = http::router(app(passwords));
    let plain = password.expose_secret();
    let old = login(&router, &emails[0], plain, None)
        .await
        .1
        .expect("old login");
    let other = login(&router, &emails[0], plain, None)
        .await
        .1
        .expect("other login");
    assert_eq!(
        current(&router, &old).await,
        StatusCode::OK,
        "no cookie preserves old sessions"
    );
    assert_eq!(
        login(&router, &emails[0], "incorrect password", Some(&old))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        current(&router, &old).await,
        StatusCode::OK,
        "failed login preserves the cookie"
    );
    let new = login(&router, &emails[0], plain, Some(&old))
        .await
        .1
        .expect("rotated login");
    assert_ne!(old.0, new.0);
    assert_eq!(
        current(&router, &old).await,
        StatusCode::UNAUTHORIZED,
        "dispatcher must forward the presented digest for revocation"
    );
    assert_eq!(current(&router, &new).await, StatusCode::OK);
    assert_eq!(
        current(&router, &other).await,
        StatusCode::OK,
        "unpresented session survives"
    );
    let foreign = login(&router, &emails[1], plain, None)
        .await
        .1
        .expect("foreign login");
    let with_foreign = login(&router, &emails[0], plain, Some(&foreign))
        .await
        .1
        .expect("login with foreign cookie");
    assert_eq!(current(&router, &with_foreign).await, StatusCode::OK);
    assert_eq!(
        current(&router, &foreign).await,
        StatusCode::OK,
        "foreign cookie survives"
    );
}

/// A known pair that finds the hash queue full must not be told apart from an unknown pair,
/// which gets the closure's answer: same status, code, scope and `Retry-After`.
#[test]
fn busy_hash_queue_answers_like_the_closed_ceiling() {
    let busy = crate::error::ApiError::unavailable();
    let closed = crate::error::ApiError::from(metrilark_identity::RateLimit {
        retry_after: std::time::Duration::from_millis(850),
        global: true,
    });
    assert_eq!(busy.status, closed.status);
    assert_eq!(busy.code, closed.code);
    assert_eq!(busy.scope, closed.scope);
    assert_eq!(busy.retry, closed.retry);
    assert_eq!(busy.details, closed.details);
}
