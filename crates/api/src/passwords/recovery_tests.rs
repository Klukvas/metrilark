//! Ignored HTTP/DB regressions: run on the disposable auth-ci fixture, no worker.
use super::{
    failures::FAILURE_WRITE_LIMIT,
    recovery_timing_tests::PHASES,
    tests::{app, engine, request, seed},
    timing_tests::{QueryObserver, fixture_json},
};
use crate::http;
use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Request, StatusCode},
    response::Response,
};
use metrilark_identity::{EmailForms, ExposeSecret, RawToken};
use metrilark_storage::auth::timing::Timing;
use std::time::Duration;
use tokio::sync::oneshot;
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;

#[derive(Clone, Copy, Debug)]
enum State {
    Available,
    Exhausted,
    Held,
    Deleted,
}
struct Fixture {
    existing: String,
    absent: String,
}
impl Fixture {
    fn new() -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let fixture = Self {
            existing: format!("recovery-existing-{id}@example.test"),
            absent: format!("recovery-absent-{id}@example.test"),
        };
        seed(&fixture.existing, "unused-recovery-password-fixture");
        fixture
    }
    fn count(&self) -> serde_json::Value {
        fixture_json(
            r#"SELECT to_json(count(*)) FROM public.notification_outbox
            WHERE kind='recovery' AND user_id=(SELECT id FROM public."user"
                WHERE email_canonical=:'email');"#,
            &self.existing,
        )
    }
    async fn state(&self, base: &http::App, state: State) {
        match state {
            State::Available => (),
            State::Exhausted => {
                let email =
                    EmailForms::parse(&self.existing).expect("parse recovery fixture email");
                for _ in 0..3 {
                    base.auth
                        .recovery(&email, base.keys.limit_mac(email.limit()))
                        .await
                        .expect("exhaust recovery fixture budget");
                }
                assert_eq!(self.count(), 3);
            }
            State::Held => {
                fixture_json(
                    r#"INSERT INTO public.registry_hold (registry_seq,kind,user_id)
                    SELECT hashtextextended(:'email',10422) & 9223372036854775807,'user',id
                    FROM public."user" WHERE email_canonical=:'email'; SELECT to_json(true);"#,
                    &self.existing,
                );
            }
            State::Deleted => {
                fixture_json(
                    r#"UPDATE public."user" SET state='deleted',deleted_at=now()
                    WHERE email_canonical=:'email'; SELECT to_json(true);"#,
                    &self.existing,
                );
            }
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        // Only this fixture's letters/hold, including on an assertion unwind.
        let cleanup = std::panic::catch_unwind(|| {
            fixture_json(
                r#"UPDATE public.notification_outbox SET state='cancelled'
                WHERE user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email')
                AND kind='recovery' AND state IN ('pending','deferred','sending');
                UPDATE public.registry_hold SET voided_at=now()
                WHERE user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email')
                AND confirmed_at IS NULL AND voided_at IS NULL; SELECT to_json(true);"#,
                &self.existing,
            )
        });
        if let Err(error) = cleanup {
            if std::thread::panicking() {
                eprintln!("recovery fixture cleanup failed during unwind");
            } else {
                std::panic::resume_unwind(error);
            }
        }
    }
}
fn input(email: &str, prefix: usize) -> Request<Body> {
    let mut input = request("/api/auth/recovery", serde_json::json!({"email":email}));
    input.extensions_mut().insert(ConnectInfo(
        format!("10.122.{prefix}.1:12345")
            .parse::<std::net::SocketAddr>()
            .expect("parse recovery request socket address"),
    ));
    input.headers_mut().insert(
        "x-request-id",
        "11111111-1111-4111-8111-111111111111"
            .parse()
            .expect("parse recovery request ID header"),
    );
    input
}
async fn snapshot(response: Response, status: StatusCode) -> (HeaderMap, Vec<u8>) {
    assert_eq!(response.status(), status);
    assert!(response.headers().get("set-cookie").is_none());
    if status == StatusCode::ACCEPTED {
        assert!(response.headers().get("retry-after").is_none());
    }
    (
        response.headers().clone(),
        to_bytes(response.into_body(), 4096)
            .await
            .expect("read recovery response body")
            .to_vec(),
    )
}
async fn boundary(state: State, with_cookie: bool) {
    let fixture = Fixture::new();
    let timing = Timing::enabled();
    let base = app(engine(1, vec![]));
    let base = http::App {
        auth: base.auth.with_timing(timing.clone()),
        ..base
    };
    fixture.state(&base, state).await;
    // An unrelated live session may add reads before the handler, but must not
    // reintroduce a session touch after recovery admission.
    let session_owner = with_cookie.then(Fixture::new);
    let raw = RawToken::generate().expect("generate recovery fixture session token");
    let digest = raw.session_digest();
    if let Some(owner) = &session_owner {
        let hex: String = digest
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        // Only a generated digest is interpolated; the address stays a psql variable.
        fixture_json(
            &format!(
                r#"INSERT INTO public.auth_session
            (id_hash,user_id,idle_expires_at,absolute_expires_at,device_label,last_seen_at)
            SELECT decode('{hex}','hex'),id,now()+interval '7 days',now()+interval '30 days',
                'recovery-fixture',now()-interval '2 hours'
            FROM public."user" WHERE email_canonical=:'email'; SELECT to_json(true);"#
            ),
            &owner.existing,
        );
    }

    // Warm the pool and prove SQLx instrumentation is active before asserting zero.
    let (result, warmup) = timing
        .collect(
            base.auth
                .ensure_writable()
                .with_subscriber(QueryObserver(timing.clone())),
        )
        .await;
    result.expect("warm recovery fixture database pool");
    assert_eq!(
        warmup
            .iter()
            .filter(|(p, _)| *p == "database_round_trip")
            .count(),
        1
    );
    let (router, _) = http::router(base.clone());
    let mut expected = None;
    for (class, email) in [&fixture.existing, &fixture.absent].into_iter().enumerate() {
        let before = fixture.count();
        let gate = base.recovery_writes.pause_next();
        let router = router.clone();
        let observed = timing.clone();
        let mut input = input(email, class);
        if with_cookie {
            input.headers_mut().insert(
                "cookie",
                format!("__Host-mlk_session={}", raw.expose().expose_secret())
                    .parse()
                    .expect("parse recovery fixture session cookie header"),
            );
            input.headers_mut().insert(
                "x-csrf-token",
                base.keys
                    .csrf(&digest)
                    .expose_secret()
                    .parse()
                    .expect("parse recovery fixture CSRF header"),
            );
        }
        let mut response = tokio::spawn(async move {
            observed
                .collect(
                    router
                        .oneshot(input)
                        .with_subscriber(QueryObserver(observed.clone())),
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), gate.started())
            .await
            .expect("both address classes must enter the background task");
        let result = tokio::time::timeout(Duration::from_secs(1), &mut response).await;
        if result.is_err() {
            gate.release();
            let _ = response.await;
            base.recovery_writes.settle().await;
            panic!("202 waited for background persistence: {state:?} class={class}");
        }
        let (response, phases) = result
            .expect("recovery response must arrive before persistence")
            .expect("join recovery boundary request task");
        let actual = snapshot(
            response.expect("serve recovery boundary request"),
            StatusCode::ACCEPTED,
        )
        .await;
        if let Some(expected) = &expected {
            assert_eq!(&actual, expected, "{state:?}");
        } else {
            expected = Some(actual);
        }
        assert_eq!(fixture.count(), before, "no write before barrier release");
        let writable = phases
            .iter()
            .position(|(p, _)| *p == "recovery_writable")
            .expect("observe recovery writability phase");
        let queries_before = phases[..writable]
            .iter()
            .filter(|(p, _)| *p == "database_round_trip")
            .count();
        assert!(
            queries_before >= 1,
            "positive SQLx control missing: {phases:?}"
        );
        if !with_cookie {
            assert_eq!(
                queries_before, 1,
                "only ensure_writable may query without a session: {phases:?}"
            );
        }
        assert_eq!(
            phases[writable + 1..]
                .iter()
                .filter(|(p, _)| *p == "database_round_trip")
                .count(),
            0,
            "no queries after writability, including middleware touch: {phases:?}"
        );
        let names: Vec<_> = phases
            .iter()
            .map(|(p, _)| *p)
            .filter(|p| *p != "database_round_trip")
            .collect();
        assert_eq!(names, PHASES, "background phases leaked into response");
        gate.release();
        base.recovery_writes.settle().await;
    }
    if let Some(owner) = &session_owner {
        assert_eq!(
            fixture_json(
                r#"SELECT to_json(bool_and(last_seen_at < now()-interval '1 hour'))
            FROM public.auth_session WHERE user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email');"#,
                &owner.existing
            ),
            true,
            "recovery skips activity touch"
        );
    }

    assert_eq!(
        fixture.count(),
        match state {
            State::Available => 1,
            State::Exhausted => 3,
            State::Held | State::Deleted => 0,
        }
    );
    assert_eq!(
        fixture_json(
            r#"SELECT to_json(count(*)) FROM public."user" WHERE email_canonical=:'email';"#,
            &fixture.absent,
        ),
        0
    );
}

#[tokio::test]
#[ignore = "requires dedicated PostgreSQL; 202 before blocked recovery transaction"]
async fn available_budget_has_identical_response_and_one_constant_query() {
    boundary(State::Available, false).await;
}
#[tokio::test]
#[ignore = "requires dedicated PostgreSQL; exhausted budget remains private"]
async fn exhausted_budget_has_identical_response_and_one_constant_query() {
    boundary(State::Exhausted, false).await;
}
#[tokio::test]
#[ignore = "requires dedicated PostgreSQL; held account remains private"]
async fn held_account_has_identical_response_and_one_constant_query() {
    boundary(State::Held, false).await;
}
#[tokio::test]
#[ignore = "requires dedicated PostgreSQL; deleted account remains private"]
async fn deleted_account_has_identical_response_and_one_constant_query() {
    boundary(State::Deleted, false).await;
}

#[tokio::test]
#[ignore = "requires dedicated PostgreSQL; live session must not add post-handler queries"]
async fn recovery_with_live_cookie_has_no_database_work_after_writability() {
    for state in [
        State::Available,
        State::Exhausted,
        State::Held,
        State::Deleted,
    ] {
        boundary(state, true).await;
    }
}

#[tokio::test]
#[ignore = "requires dedicated PostgreSQL; 24 requests across independent API instances"]
async fn concurrent_recovery_on_two_instances_queues_exactly_three_letters() {
    let fixture = Fixture::new();
    let instances = [app(engine(1, vec![])), app(engine(1, vec![]))];
    let routers = instances.clone().map(|base| http::router(base).0);
    let mut requests = tokio::task::JoinSet::new();
    for index in 0..24 {
        let router = routers[index % 2].clone();
        let input = input(&fixture.existing, index);
        requests.spawn(async move {
            router
                .oneshot(input)
                .await
                .expect("serve concurrent recovery request")
        });
    }
    while let Some(response) = requests.join_next().await {
        snapshot(
            response.expect("join concurrent recovery request task"),
            StatusCode::ACCEPTED,
        )
        .await;
    }
    for base in &instances {
        base.recovery_writes.settle().await;
    }
    assert_eq!(
        fixture.count(),
        3,
        "one shared HMAC budget under advisory lock 10402"
    );
}

#[tokio::test]
#[ignore = "requires dedicated PostgreSQL; fills all recovery slots without polling rejected work"]
async fn overflow_rejects_both_classes_with_identical_503_and_no_inline_work() {
    let fixture = Fixture::new();
    let base = app(engine(1, vec![]));
    let recorder = metrilark_server::metrics::recorder_builder()
        .expect("build recovery overflow metrics recorder")
        .build_recorder();
    let handle = recorder.handle();
    let _local = metrics::set_default_local_recorder(&recorder);
    let mut releases = Vec::new();
    for _ in 0..FAILURE_WRITE_LIMIT {
        let (release, blocked) = oneshot::channel();
        releases.push(release);
        base.recovery_writes
            .try_submit(async move {
                blocked.await.expect("release occupied recovery slot");
                Ok(())
            })
            .expect("occupy available recovery write slot");
    }
    let (router, _) = http::router(base.clone());
    let mut expected = None;
    for (class, email) in [&fixture.existing, &fixture.absent].into_iter().enumerate() {
        let response = tokio::time::timeout(
            Duration::from_secs(1),
            router.clone().oneshot(input(email, class)),
        )
        .await
        .expect("overflow never waits inline")
        .expect("serve overflowing recovery request");
        let actual = snapshot(response, StatusCode::SERVICE_UNAVAILABLE).await;
        assert_eq!(actual.0["retry-after"], "1");
        let body: serde_json::Value =
            serde_json::from_slice(&actual.1).expect("decode recovery overflow response JSON");
        assert_eq!(body["code"], "temporarily_unavailable");
        if let Some(expected) = &expected {
            assert_eq!(&actual, expected);
        } else {
            expected = Some(actual);
        }
    }
    assert_eq!(fixture.count(), 0);
    let metrics = handle.render();
    let samples: Vec<_> = metrics
        .lines()
        .filter(|line| line.starts_with("auth_recovery_write_failures_total{"))
        .collect();
    assert_eq!(
        samples,
        [r#"auth_recovery_write_failures_total{code="overflow"} 2"#]
    );
    for release in releases {
        release
            .send(())
            .expect("release occupied recovery write slot");
    }
    base.recovery_writes.settle().await;
    assert_eq!(
        fixture.count(),
        0,
        "rejected recovery must never be queued or run inline"
    );
}

#[tokio::test]
#[ignore = "requires dedicated PostgreSQL; shutdown waits for admitted recovery"]
async fn shutdown_waits_for_recovery_and_rejects_late_requests() {
    let fixture = Fixture::new();
    let base = app(engine(1, vec![]));
    let gate = base.recovery_writes.pause_next();
    let (router, _) = http::router(base.clone());
    snapshot(
        router
            .clone()
            .oneshot(input(&fixture.existing, 0))
            .await
            .expect("serve admitted recovery request before shutdown"),
        StatusCode::ACCEPTED,
    )
    .await;
    gate.started().await;
    let drain = base.recovery_writes.shutdown();
    tokio::pin!(drain);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut drain)
            .await
            .is_err()
    );
    for (class, email) in [&fixture.existing, &fixture.absent].into_iter().enumerate() {
        snapshot(
            router
                .clone()
                .oneshot(input(email, class + 1))
                .await
                .expect("serve late recovery request during shutdown"),
            StatusCode::SERVICE_UNAVAILABLE,
        )
        .await;
    }
    assert_eq!(fixture.count(), 0);
    gate.release();
    drain.await;
    assert_eq!(fixture.count(), 1);
}

#[tokio::test]
#[ignore = "requires dedicated PostgreSQL; post-response pool failure and five-second deadline"]
async fn background_database_error_and_deadline_keep_202_and_count_closed_codes() {
    for deadline in [false, true] {
        let recorder = metrilark_server::metrics::recorder_builder()
            .expect("build recovery background failure metrics recorder")
            .build_recorder();
        let handle = recorder.handle();
        let _local = metrics::set_default_local_recorder(&recorder);
        let fixture = Fixture::new();
        let base = app(engine(1, vec![]));
        let gate = base.recovery_writes.pause_next();
        let (router, _) = http::router(base.clone());
        snapshot(
            router
                .oneshot(input(&fixture.existing, 0))
                .await
                .expect("serve recovery request before background failure"),
            StatusCode::ACCEPTED,
        )
        .await;
        gate.started().await;
        if !deadline {
            base.auth.close_pool_for_test().await;
            gate.release();
        }
        base.recovery_writes.settle().await;
        let code = if deadline { "deadline" } else { "error" };
        let sample = format!("auth_recovery_write_failures_total{{code=\"{code}\"}} 1");
        let metrics = handle.render();
        let samples: Vec<_> = metrics
            .lines()
            .filter(|line| line.starts_with("auth_recovery_write_failures_total{"))
            .collect();
        assert_eq!(samples, [sample], "{metrics}");
        assert!(!metrics.contains(&fixture.existing));
        assert_eq!(fixture.count(), 0);
    }
}
