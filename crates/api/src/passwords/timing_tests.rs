//! Slow, opt-in profile through the real HTTP dispatch, with warmed pools.
use super::tests::{app, engine, request, seed};
use crate::http;
use axum::{body::to_bytes, http::StatusCode};
use metrilark_identity::{EmailForms, ExposeSecret, SecretString};
use metrilark_storage::auth::timing;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use tower::ServiceExt;
fn percentile(values: &mut [f64], p: usize) -> f64 {
    values.sort_by(f64::total_cmp);
    values[(values.len() * p).div_ceil(100) - 1]
}
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL; N=200 per class"]
async fn failed_login_cost_profile() {
    let passwords = engine(1, vec![]);
    let hash = passwords
        .hash_new(
            &SecretString::from("violet copper nebula 91!"),
            &EmailForms::parse("profile@example.test").unwrap(),
        )
        .await
        .unwrap();
    let emails: Vec<[String; 2]> = (0..210)
        .map(|_| {
            std::array::from_fn(|_| {
                format!("timing-{}@example.test", uuid::Uuid::new_v4().simple())
            })
        })
        .collect();
    // Seed every account before warmup, so fixture writes cannot condition one sample class.
    for pair in &emails {
        seed(&pair[0], hash.phc.expose_secret());
    }
    let timing = timing::Timing::enabled();
    let base = app(passwords);
    let (router, _) = http::router(http::App {
        auth: base.auth.with_timing(timing.clone()),
        ..base
    });
    let mut observations: [BTreeMap<&str, Vec<f64>>; 2] = Default::default();
    for (iteration, pair) in emails.iter().enumerate() {
        // Alternate ordering, and a fresh address/budget per request, as the gate does.
        for class in [iteration % 2, 1 - iteration % 2] {
            let email = &pair[class];
            let mut input = request(
                "/api/auth/login",
                serde_json::json!({"email":email,"password":"incorrect password"}),
            );
            let index = iteration * 2 + class;
            input.extensions_mut().insert(axum::extract::ConnectInfo(
                format!("10.{}.{}.1:12345", index / 256, index % 256)
                    .parse::<std::net::SocketAddr>()
                    .unwrap(),
            ));
            let start = Instant::now();
            let (response, phases) = timing.collect(router.clone().oneshot(input)).await;
            let response = response.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert!(response.headers().get("set-cookie").is_none());
            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
            let total = start.elapsed();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["code"], "invalid_credentials");
            if iteration >= 10 {
                let target = &mut observations[class];
                target
                    .entry("total")
                    .or_default()
                    .push(total.as_secs_f64() * 1000.);
                let argon: Duration = phases
                    .iter()
                    .filter(|(name, _)| *name == "argon2")
                    .map(|(_, elapsed)| *elapsed)
                    .sum();
                target
                    .entry("residual")
                    .or_default()
                    .push(total.saturating_sub(argon).as_secs_f64() * 1000.);
                for phase in [
                    "credentials",
                    "argon2",
                    "finish_begin",
                    "finish_reads",
                    "failure_queries",
                    "commit",
                ] {
                    let elapsed: Duration = phases
                        .iter()
                        .filter(|(name, _)| *name == phase)
                        .map(|(_, elapsed)| *elapsed)
                        .sum();
                    target
                        .entry(phase)
                        .or_default()
                        .push(elapsed.as_secs_f64() * 1000.);
                }
            }
            if iteration % 50 == 0 && class == 0 {
                eprintln!("profile progress {iteration}/210");
            }
            tokio::time::sleep(Duration::from_millis(70)).await;
        }
    }
    for (class, samples) in observations.iter_mut().enumerate() {
        for (phase, values) in samples {
            let p50 = percentile(values, 50);
            let p95 = percentile(values, 95);
            eprintln!(
                "PROFILE class={} phase={phase} n={} p50_ms={p50:.3} p95_ms={p95:.3}",
                ["existing", "absent"][class],
                values.len()
            );
        }
    }
    for p in [50, 95] {
        let existing = percentile(observations[0].get_mut("residual").unwrap(), p);
        let absent = percentile(observations[1].get_mut("residual").unwrap(), p);
        let limit = if p == 50 { 2. } else { 5. };
        assert!(
            (existing - absent).abs() < limit,
            "residual p{p} delta {:.3}ms >= {limit}ms",
            (existing - absent).abs()
        );
    }
}

pub(super) fn fixture_json(sql: &str, email: &str) -> serde_json::Value {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let settings = super::tests::settings("postgres");
    let mut child = Command::new("psql")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("fixture PATH"))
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
        .expect("fixture psql client");
    child
        .stdin
        .take()
        .expect("fixture psql stdin")
        .write_all(sql.as_bytes())
        .expect("fixture SQL input");
    let output = child.wait_with_output().expect("fixture psql output");
    assert!(
        output.status.success(),
        "fixture query failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("fixture JSON")
}
pub(super) fn account_state(email: &str) -> serde_json::Value {
    fixture_json(
        r#"SELECT json_build_object(
        'failed_streak', (SELECT failed_streak FROM public."user" WHERE email_canonical=:'email'),
        'disabled', (SELECT disabled_at IS NOT NULL FROM public.authenticator WHERE user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email') AND kind='password'),
        'failure_count', (SELECT sum(count) FROM public.account_event WHERE user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email') AND action='login.failed'),
        'failure_rows', (SELECT count(*) FROM public.account_event WHERE user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email') AND action='login.failed'),
        'failure_hours', (SELECT count(DISTINCT hour_utc) FROM public.account_event WHERE user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email') AND action='login.failed'),
        'disable_events', (SELECT count(*) FROM public.account_event WHERE user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email') AND action='password.disabled'),
        'disable_notices', (SELECT count(*) FROM public.notification_outbox WHERE user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email') AND kind='password.disabled'));
"#,
        email,
    )
}
fn row_counts() -> serde_json::Value {
    fixture_json(
        r#"SELECT json_build_array(
        (SELECT count(*) FROM public."user"),
        (SELECT count(*) FROM public.authenticator),
        (SELECT count(*) FROM public.account_event),
        (SELECT count(*) FROM public.auth_session),
        (SELECT count(*) FROM public.notification_outbox),
        (SELECT count(*) FROM public.one_time_token),
        (SELECT count(*) FROM public.registration_request));"#,
        "unused@example.test",
    )
}
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL; exercises the 100-failure boundary"]
async fn failed_login_preserves_streak_disable_and_absent_privacy() {
    let passwords = engine(1, vec![]);
    let email = format!("failures-{}@example.test", uuid::Uuid::new_v4().simple());
    let parsed = EmailForms::parse(&email).unwrap();
    let hash = passwords
        .hash_new(&SecretString::from("violet copper nebula 91!"), &parsed)
        .await
        .unwrap();
    seed(&email, hash.phc.expose_secret());
    let base = app(passwords);
    async fn wrong(base: &http::App, email: &str) -> Vec<u8> {
        // Fresh process budgets isolate storage semantics; rate-limiter boundaries have their own tests.
        let fresh = http::App {
            rates: std::sync::Arc::new(metrilark_identity::AuthRateLimiter::new().unwrap()),
            ..base.clone()
        };
        let (router, _) = http::router(fresh);
        let response = router
            .oneshot(request(
                "/api/auth/login",
                serde_json::json!({"email":email,"password":"incorrect password"}),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(response.headers().get("set-cookie").is_none());
        assert!(response.headers().get("retry-after").is_none());
        let body = to_bytes(response.into_body(), 4096).await.unwrap().to_vec();
        base.login_failures.settle().await;
        let decoded: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(decoded["code"], "invalid_credentials");
        body
    }
    for failures in 1..=100 {
        wrong(&base, &email).await;
        if [1, 99, 100].contains(&failures) {
            let state = account_state(&email);
            assert_eq!(state["failed_streak"], failures);
            assert_eq!(state["failure_count"], failures);
            assert_eq!(state["failure_rows"], state["failure_hours"]);
            assert!(state["failure_rows"].as_u64().unwrap() >= 1);
            assert_eq!(state["disabled"], failures == 100);
            assert_eq!(state["disable_events"], u64::from(failures == 100));
            assert_eq!(state["disable_notices"], u64::from(failures == 100));
        }
    }
    let before = row_counts();
    let state = account_state(&email);
    for _ in 0..3 {
        wrong(
            &base,
            &format!("absent-{}@example.test", uuid::Uuid::new_v4().simple()),
        )
        .await;
        wrong(&base, &email).await;
    }
    assert_eq!(
        row_counts(),
        before,
        "unknown/disabled login must not create records"
    );
    assert_eq!(
        account_state(&email),
        state,
        "disabled credential has no new failures or notices"
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL; checks recovery mail-budget responses"]
async fn recovery_exhausted_mail_budget_has_the_same_response_for_both_classes() {
    let existing = format!(
        "recovery-budget-{}@example.test",
        uuid::Uuid::new_v4().simple()
    );
    let absent = format!(
        "recovery-absent-{}@example.test",
        uuid::Uuid::new_v4().simple()
    );
    seed(&existing, "unused-password-fixture");
    let base = app(engine(1, vec![]));
    let (router, _) = http::router(base.clone());
    let mut responses = Vec::new();
    for attempt in 0..4 {
        for (class, email) in [&existing, &absent].into_iter().enumerate() {
            let mut input = request("/api/auth/recovery", serde_json::json!({"email":email}));
            // Separate IP budgets make the fourth request reach the outbox budget.
            input.extensions_mut().insert(axum::extract::ConnectInfo(
                format!("10.99.{}.1:12345", attempt * 2 + class)
                    .parse::<std::net::SocketAddr>()
                    .unwrap(),
            ));
            input.headers_mut().insert(
                "x-request-id",
                "11111111-1111-4111-8111-111111111111".parse().unwrap(),
            );
            let response = router.clone().oneshot(input).await.unwrap();
            assert_eq!(response.status(), StatusCode::ACCEPTED);
            responses.push((
                response.headers().clone(),
                to_bytes(response.into_body(), 4096).await.unwrap(),
            ));
        }
    }
    base.recovery_writes.settle().await;
    assert!(responses.windows(2).all(|pair| pair[0] == pair[1]));
    for (email, expected) in [(&existing, 3), (&absent, 0)] {
        assert_eq!(
            fixture_json(
                r#"SELECT count(*) FROM public.notification_outbox WHERE kind='recovery' AND user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email');"#,
                email,
            ),
            expected,
        );
    }
}

/// Observe actual SQLx executions in the request task, including middleware.
/// Spawned persistence has its own task and is intentionally outside this scope.
#[derive(Debug)]
pub(super) struct QueryObserver(pub(super) timing::Timing);
impl tracing::Subscriber for QueryObserver {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target() == "sqlx::query"
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if event.metadata().target() == "sqlx::query" {
            self.0.point("database_round_trip");
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL; observes real SQLx queries through middleware"]
async fn failed_login_has_no_database_round_trip_after_argon2_with_or_without_cookie() {
    use tracing::instrument::WithSubscriber;
    let passwords = engine(1, vec![]);
    let email = format!("structure-{}@example.test", uuid::Uuid::new_v4().simple());
    let hash = passwords
        .hash_new(
            &SecretString::from("violet copper nebula 91!"),
            &EmailForms::parse(&email).unwrap(),
        )
        .await
        .unwrap();
    seed(&email, hash.phc.expose_secret());
    let base = app(passwords);
    let (router, _) = http::router(base.clone());
    let response = router
        .clone()
        .oneshot(request(
            "/api/auth/login",
            serde_json::json!({
                "email":email,"password":"violet copper nebula 91!"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    let csrf = body["csrf_token"].as_str().unwrap();
    fixture_json(
        r#"UPDATE public.auth_session SET last_seen_at=now()-interval '2 hours' WHERE user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email'); SELECT to_json(true);"#,
        &email,
    );
    for with_cookie in [false, true] {
        for existing in [false, true] {
            let timing = timing::Timing::enabled();
            let fresh = http::App {
                auth: base.auth.clone().with_timing(timing.clone()),
                rates: std::sync::Arc::new(metrilark_identity::AuthRateLimiter::new().unwrap()),
                ..base.clone()
            };
            let (router, _) = http::router(fresh);
            let mut input = request(
                "/api/auth/login",
                serde_json::json!({
                    "email": if existing { email.clone() } else { format!("absent-{}@example.test",uuid::Uuid::new_v4().simple()) },
                    "password":"incorrect password"
                }),
            );
            if with_cookie {
                input
                    .headers_mut()
                    .insert("cookie", cookie.parse().unwrap());
                input
                    .headers_mut()
                    .insert("x-csrf-token", csrf.parse().unwrap());
            }
            let (response, phases) = timing
                .collect(
                    router
                        .oneshot(input)
                        .with_subscriber(QueryObserver(timing.clone())),
                )
                .await;
            assert_eq!(response.unwrap().status(), StatusCode::UNAUTHORIZED);
            let argon = phases
                .iter()
                .position(|(name, _)| *name == "argon2")
                .expect("real Argon2 ran");
            assert!(
                phases[..argon]
                    .iter()
                    .filter(|(name, _)| *name == "database_round_trip")
                    .count()
                    >= 4,
                "positive control: credentials/writability queries observed"
            );
            assert_eq!(
                phases[argon + 1..]
                    .iter()
                    .filter(|(name, _)| *name == "database_round_trip")
                    .count(),
                0,
                "existing={existing} cookie={with_cookie}: {phases:?}"
            );
        }
    }
    base.login_failures.settle().await;
    let touched = r#"SELECT to_json(bool_and(last_seen_at>now()-interval '1 hour')) FROM public.auth_session WHERE user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email');"#;
    assert_eq!(fixture_json(touched, &email), false, "login skips touch");
    let mut input = request("/api/me/sessions", serde_json::json!({}));
    *input.method_mut() = axum::http::Method::GET;
    input
        .headers_mut()
        .insert("cookie", cookie.parse().unwrap());
    let response = router.oneshot(input).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        fixture_json(touched, &email),
        true,
        "other routes still touch"
    );
}
