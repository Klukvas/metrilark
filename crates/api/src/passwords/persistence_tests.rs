//! Real response and persistence boundaries against the owned PostgreSQL fixture.
use super::tests::{app, engine, request, seed, settings};
use crate::http;
use axum::body::to_bytes;
use axum::http::StatusCode;
use metrilark_identity::{EmailForms, ExposeSecret, SecretString};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
};
use tower::ServiceExt;

#[derive(Clone, Copy, Debug)]
enum Reset {
    None,
    Login,
    StepUp,
}

async fn delayed_failure(reset: Reset, with_cookie: bool) {
    let passwords = engine(1, vec![]);
    let email = format!("reset-{}@example.test", uuid::Uuid::new_v4().simple());
    let parsed = EmailForms::parse(&email).expect("owned fixture");
    let hash = passwords
        .hash_new(&SecretString::from("violet copper nebula 91!"), &parsed)
        .await
        .expect("owned fixture");
    seed(&email, hash.phc.expose_secret());
    // Separate admission queues and rate budgets model two API instances.
    let base = app(passwords);
    let other = app(engine(1, vec![]));
    let (router, _) = http::router(base.clone());
    let (other_router, _) = http::router(other.clone());
    let login = || {
        request(
            "/api/auth/login",
            serde_json::json!({"email":email,"password":"violet copper nebula 91!"}),
        )
    };
    let response = other_router
        .clone()
        .oneshot(login())
        .await
        .expect("owned fixture");
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .expect("owned fixture")
        .split(';')
        .next()
        .expect("owned fixture")
        .to_owned();
    let body: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 65536)
            .await
            .expect("owned fixture"),
    )
    .expect("owned fixture");
    let csrf = body["csrf_token"].as_str().expect("owned fixture");
    super::timing_tests::fixture_json(
        r#"UPDATE public."user" SET failed_streak=99 WHERE email_canonical=:'email'; SELECT to_json(true);"#,
        &email,
    );
    let gate = base.login_failures.pause_next();
    let mut input = request(
        "/api/auth/login",
        serde_json::json!({"email":email,"password":"incorrect password"}),
    );
    if with_cookie {
        input
            .headers_mut()
            .insert("cookie", cookie.parse().expect("owned fixture"));
        input
            .headers_mut()
            .insert("x-csrf-token", csrf.parse().expect("owned fixture"));
    }
    let mut response = tokio::spawn(router.oneshot(input));
    tokio::time::timeout(std::time::Duration::from_secs(2), gate.started())
        .await
        .expect("background write reached barrier");
    let result = tokio::time::timeout(std::time::Duration::from_secs(1), &mut response).await;
    if result.is_err() {
        gate.release();
        response
            .await
            .expect("owned fixture")
            .expect("owned fixture");
        base.login_failures.settle().await;
        panic!("401 waited for blocked background write: {reset:?} cookie={with_cookie}");
    }
    let response = result
        .expect("owned fixture")
        .expect("owned fixture")
        .expect("owned fixture");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(response.headers().get("set-cookie").is_none());
    let body: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 4096)
            .await
            .expect("owned fixture"),
    )
    .expect("owned fixture");
    assert_eq!(body["code"], "invalid_credentials");
    assert_eq!(
        super::timing_tests::account_state(&email)["failed_streak"],
        99
    );
    match reset {
        Reset::None => (),
        Reset::Login => {
            let response = other_router.oneshot(login()).await.expect("owned fixture");
            assert_eq!(response.status(), StatusCode::OK);
        }
        Reset::StepUp => {
            let mut input = request(
                "/api/auth/reauth",
                serde_json::json!({"password":"violet copper nebula 91!"}),
            );
            input
                .headers_mut()
                .insert("cookie", cookie.parse().expect("owned fixture"));
            input
                .headers_mut()
                .insert("x-csrf-token", csrf.parse().expect("owned fixture"));
            assert_eq!(
                other_router
                    .oneshot(input)
                    .await
                    .expect("owned fixture")
                    .status(),
                StatusCode::OK
            );
        }
    }
    if !matches!(reset, Reset::None) {
        assert_eq!(
            super::timing_tests::account_state(&email)["failed_streak"],
            0
        );
    }
    gate.release();
    base.login_failures.settle().await;
    let state = super::timing_tests::account_state(&email);
    let counted = matches!(reset, Reset::None);
    assert_eq!(
        state["failed_streak"],
        if counted { 100 } else { 0 },
        "{reset:?} cookie={with_cookie}"
    );
    assert_eq!(state["disabled"], counted);
    assert_eq!(state["disable_events"], u64::from(counted));
    assert_eq!(state["disable_notices"], u64::from(counted));
    // ADR-0003 §14 records attempts; §8 resets only consecutive failures.
    assert_eq!(state["failure_count"], 1);
    if !counted {
        let candidate = other
            .auth
            .password_candidate(&parsed)
            .await
            .expect("owned fixture")
            .expect("owned fixture");
        assert_eq!(
            candidate.password.phc.expose_secret(),
            hash.phc.expose_secret(),
            "no rehash masked the reset race"
        );
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL; response must beat a blocked child task"]
async fn failed_login_returns_401_before_background_write_without_cookie() {
    delayed_failure(Reset::None, false).await;
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL; response must beat a blocked child task"]
async fn failed_login_returns_401_before_background_write_with_live_cookie() {
    delayed_failure(Reset::None, true).await;
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL; deterministic miss, success, delayed write order"]
async fn delayed_failure_cannot_undo_login_or_stepup_reset() {
    for reset in [Reset::Login, Reset::StepUp] {
        for with_cookie in [false, true] {
            delayed_failure(reset, with_cookie).await;
        }
    }
}

struct LockedUser(Child);
impl LockedUser {
    fn new(email: &str) -> Self {
        let settings = settings("postgres");
        let mut child = Command::new("psql")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("owned fixture"))
            .args([
                "-X",
                "-qAt",
                "-h",
                &settings.host,
                "-p",
                &settings.port.to_string(),
                "-U",
                "postgres",
                "-d",
                &settings.database,
                "-v",
                "ON_ERROR_STOP=1",
                "-v",
                &format!("email={email}"),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("owned fixture");
        child
            .stdin
            .as_mut()
            .expect("owned fixture")
            .write_all(
                br#"BEGIN; SELECT id FROM public."user" WHERE email_canonical=:'email' FOR UPDATE;
"#,
            )
            .expect("owned fixture");
        let mut ready = String::new();
        BufReader::new(child.stdout.take().expect("owned fixture"))
            .read_line(&mut ready)
            .expect("owned fixture");
        assert!(!ready.trim().is_empty(), "fixture row lock acquired");
        Self(child)
    }
}
impl Drop for LockedUser {
    fn drop(&mut self) {
        // Closing stdin makes psql exit and roll its transaction back, even on panic.
        drop(self.0.stdin.take());
        self.0.wait().expect("release fixture lock");
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL; parks background writes behind a real row lock"]
async fn pending_failure_writes_do_not_retain_request_rate_reservations() {
    let passwords = engine(1, vec![]);
    let existing = format!("parked-{}@example.test", uuid::Uuid::new_v4().simple());
    let absent = format!("absent-{}@example.test", uuid::Uuid::new_v4().simple());
    let hash = passwords
        .hash_new(
            &SecretString::from("violet copper nebula 91!"),
            &EmailForms::parse(&existing).expect("owned fixture"),
        )
        .await
        .expect("owned fixture");
    seed(&existing, hash.phc.expose_secret());
    let base = app(passwords);
    let lock = LockedUser::new(&existing);
    let (router, _) = http::router(base.clone());
    // Existing writes cannot complete. Both classes must still admit all three
    // attempts, then enforce the same one-minute backoff on the fourth.
    for attempt in 0..4 {
        for email in [&existing, &absent] {
            let response = router
                .clone()
                .oneshot(request(
                    "/api/auth/login",
                    serde_json::json!({"email":email,"password":"incorrect password"}),
                ))
                .await
                .expect("owned fixture");
            assert_eq!(
                response.status(),
                if attempt < 3 {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::TOO_MANY_REQUESTS
                },
                "attempt {attempt}"
            );
        }
    }
    drop(lock);
    base.login_failures.shutdown().await;
    let state = super::timing_tests::account_state(&existing);
    assert_eq!(state["failed_streak"], 3);
    assert_eq!(state["failure_count"], 3);
}

const CLOSURE_SECS: u64 = 1;

/// Trips the global ceiling through the limiter, then waits for the governor to refill
/// a token: the closure lasts one second, so the request after this still meets it, while
/// its own failure is within budget and cannot be what produces the 503.
/// Returns when the arming started, so callers can tell a stalled machine from a bug.
async fn close_global_ceiling(app: &crate::http::App) -> std::time::Instant {
    let armed = std::time::Instant::now();
    for index in 0..40 {
        let email = EmailForms::parse(&format!("ceiling{index}@example.test")).expect("email");
        let _ = app.rates.record_failure(&email);
    }
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    armed
}

struct ClosedAnswer {
    status: StatusCode,
    retry: Option<String>,
    body: serde_json::Value,
    /// The closure may already have lapsed before the request was admitted.
    stalled: bool,
}

async fn closed_login(
    router: &axum::Router,
    app: &crate::http::App,
    email: &str,
    password: &str,
) -> ClosedAnswer {
    let armed = close_global_ceiling(app).await;
    let response = router
        .clone()
        .oneshot(request(
            "/api/auth/login",
            serde_json::json!({"email":email,"password":password}),
        ))
        .await
        .expect("owned fixture");
    let status = response.status();
    let retry = response
        .headers()
        .get("retry-after")
        .map(|value| value.to_str().expect("ascii").to_owned());
    let mut body: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 65536)
            .await
            .expect("owned fixture"),
    )
    .expect("owned fixture");
    if let Some(object) = body.as_object_mut() {
        object.remove("request_id");
    }
    let stalled = armed.elapsed() > std::time::Duration::from_secs(CLOSURE_SECS);
    ClosedAnswer {
        status,
        retry,
        body,
        stalled,
    }
}

/// Runs the scenario for one fresh account. `false` means the machine stalled for longer
/// than the closure lasts, so the 401 proves nothing; a 401 within the second is a real bug.
async fn closed_ceiling_scenario() -> bool {
    let passwords = engine(1, vec![]);
    let email = format!("known-{}@example.test", uuid::Uuid::new_v4().simple());
    let parsed = EmailForms::parse(&email).expect("owned fixture");
    let hash = passwords
        .hash_new(&SecretString::from("violet copper nebula 91!"), &parsed)
        .await
        .expect("owned fixture");
    seed(&email, hash.phc.expose_secret());
    let base = app(passwords);
    let (router, _) = http::router(base.clone());
    let first = router
        .clone()
        .oneshot(request(
            "/api/auth/login",
            serde_json::json!({"email":email,"password":"violet copper nebula 91!"}),
        ))
        .await
        .expect("owned fixture");
    assert_eq!(
        first.status(),
        StatusCode::OK,
        "first login makes the pair known"
    );
    let wrong = closed_login(&router, &base, &email, "incorrect password").await;
    if wrong.status == StatusCode::UNAUTHORIZED && wrong.stalled {
        return false;
    }
    assert_eq!(wrong.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(wrong.body["code"], "temporarily_unavailable");
    assert_eq!(wrong.retry.as_deref(), Some("1"));
    base.login_failures.settle().await;
    let state = super::timing_tests::account_state(&email);
    assert_eq!(
        state["failed_streak"], 1,
        "the failure is recorded as usual"
    );
    assert_eq!(state["failure_count"], 1);
    let absent = format!("absent-{}@example.test", uuid::Uuid::new_v4().simple());
    let unknown = closed_login(&router, &base, &absent, "incorrect password").await;
    if unknown.status == StatusCode::UNAUTHORIZED && unknown.stalled {
        return false;
    }
    assert_eq!(
        (wrong.status, wrong.retry, wrong.body),
        (unknown.status, unknown.retry, unknown.body),
        "same answer for an unknown pair"
    );
    let correct = closed_login(&router, &base, &email, "violet copper nebula 91!").await;
    assert_eq!(
        correct.status,
        StatusCode::OK,
        "a correct password still logs in"
    );
    true
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL; arms the global login ceiling for about one second"]
async fn closed_ceiling_answers_known_pair_failure_like_an_unknown_pair() {
    // A stalled machine can outlast the one-second closure; the scenario is then repeated
    // with a fresh account, never by arming the same account again.
    for _ in 0..3 {
        if closed_ceiling_scenario().await {
            return;
        }
    }
    panic!("the machine stalled past the closure in every attempt");
}
