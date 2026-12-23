//! Ignored HTTP/DB regressions for SEC-12: run on the disposable auth-ci fixture, no worker.
//! The registration transaction must run after the 202 for every address class.
use super::{
    failures::FAILURE_WRITE_LIMIT,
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
use metrilark_identity::EmailForms;
use metrilark_storage::auth::timing::Timing;
use std::time::Duration;
use tokio::sync::oneshot;
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;

const REGISTRATION_METRIC: &str = "auth_registration_write_failures_total{";

#[derive(Clone, Copy, Debug)]
enum Class {
    New,
    Existing,
    Held,
    Exhausted,
}
const CLASSES: [Class; 4] = [Class::New, Class::Existing, Class::Held, Class::Exhausted];

/// One address of one class. Letters and holds are removed on drop.
struct Address {
    email: String,
}
impl Address {
    async fn new(class: Class, base: &http::App) -> Self {
        // `seed` stores the address as its own canonical form, so it must
        // already be lower case or the product never finds the owner.
        let class_name = format!("{class:?}").to_ascii_lowercase();
        let address = Self {
            email: format!(
                "registration-{class_name}-{}@example.test",
                uuid::Uuid::new_v4().simple()
            ),
        };
        if !matches!(class, Class::New) {
            seed(&address.email, "unused-registration-password-fixture");
        }
        match class {
            Class::New | Class::Existing => (),
            Class::Held => {
                fixture_json(
                    r#"INSERT INTO public.registry_hold (registry_seq,kind,user_id)
                    SELECT hashtextextended(:'email',10422) & 9223372036854775807,'user',id
                    FROM public."user" WHERE email_canonical=:'email'; SELECT to_json(true);"#,
                    &address.email,
                );
            }
            Class::Exhausted => {
                let email = EmailForms::parse(&address.email).expect("parse registration fixture");
                for _ in 0..3 {
                    base.auth
                        .registration(&email, base.keys.limit_mac(email.limit()))
                        .await
                        .expect("exhaust registration fixture budget");
                }
                // The owner was found: the budget is spent by existing-address letters.
                assert_eq!(
                    address.letters(),
                    serde_json::json!({"registration.exists": 3})
                );
            }
        }
        address
    }
    /// Letters of this address by outbox kind, so the branch a class took is visible.
    fn letters(&self) -> serde_json::Value {
        fixture_json(
            r#"SELECT coalesce(json_object_agg(kind,letters),'{}'::json) FROM (
                SELECT kind,count(*) AS letters FROM public.notification_outbox
                WHERE recipient=:'email'
                OR user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email')
                GROUP BY kind) by_kind;"#,
            &self.email,
        )
    }
}
impl Drop for Address {
    fn drop(&mut self) {
        let cleanup = std::panic::catch_unwind(|| {
            fixture_json(
                r#"UPDATE public.notification_outbox SET state='cancelled'
                WHERE (recipient=:'email'
                    OR user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email'))
                AND state IN ('pending','deferred','sending');
                UPDATE public.registry_hold SET voided_at=now()
                WHERE user_id=(SELECT id FROM public."user" WHERE email_canonical=:'email')
                AND confirmed_at IS NULL AND voided_at IS NULL; SELECT to_json(true);"#,
                &self.email,
            )
        });
        if let Err(error) = cleanup {
            if std::thread::panicking() {
                eprintln!("registration fixture cleanup failed during unwind");
            } else {
                std::panic::resume_unwind(error);
            }
        }
    }
}

fn input(email: &str, prefix: usize) -> Request<Body> {
    let mut input = request("/api/auth/register", serde_json::json!({"email":email}));
    input.extensions_mut().insert(ConnectInfo(
        format!("10.123.{prefix}.1:12345")
            .parse::<std::net::SocketAddr>()
            .expect("parse registration request socket address"),
    ));
    input.headers_mut().insert(
        "x-request-id",
        "11111111-1111-4111-8111-111111111111"
            .parse()
            .expect("parse registration request ID header"),
    );
    input
}
async fn snapshot(response: Response, status: StatusCode) -> (HeaderMap, Vec<u8>) {
    assert_eq!(response.status(), status);
    assert!(response.headers().get("set-cookie").is_none());
    (
        response.headers().clone(),
        to_bytes(response.into_body(), 4096)
            .await
            .expect("read registration response body")
            .to_vec(),
    )
}
/// Outbox kinds written by `PgAuth::registration`: a new address gets
/// `registration`, an owner `registration.exists`, a held owner nothing.
fn expected_letters(class: Class) -> serde_json::Value {
    match class {
        Class::New => serde_json::json!({"registration": 1}),
        Class::Existing => serde_json::json!({"registration.exists": 1}),
        Class::Held => serde_json::json!({}),
        Class::Exhausted => serde_json::json!({"registration.exists": 3}),
    }
}
fn metric_samples(rendered: &str) -> Vec<&str> {
    rendered
        .lines()
        .filter(|line| line.starts_with(REGISTRATION_METRIC))
        .collect()
}

/// Mutation: calling `registration` inline in the handler never starts the
/// gated background task and writes before the barrier, so this fails.
#[tokio::test]
#[ignore = "requires dedicated PostgreSQL; 202 before blocked registration transaction"]
async fn register_existing_absent_held_exhausted_have_identical_response_and_one_constant_query() {
    let timing = Timing::enabled();
    let base = app(engine(1, vec![]));
    let base = http::App {
        auth: base.auth.with_timing(timing.clone()),
        ..base
    };
    // Warm the pool and prove SQLx instrumentation is active before asserting counts.
    let (result, warmup) = timing
        .collect(
            base.auth
                .ensure_writable()
                .with_subscriber(QueryObserver(timing.clone())),
        )
        .await;
    result.expect("warm registration fixture database pool");
    assert_eq!(
        warmup
            .iter()
            .filter(|(p, _)| *p == "database_round_trip")
            .count(),
        1
    );
    let (router, _) = http::router(base.clone());
    let mut expected = None;
    let mut addresses = Vec::new();
    for (index, class) in CLASSES.into_iter().enumerate() {
        let address = Address::new(class, &base).await;
        let before = address.letters();
        let gate = base.registration_writes.pause_next();
        let observed = timing.clone();
        let router = router.clone();
        let input = input(&address.email, index);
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
            .unwrap_or_else(|_| panic!("{class:?} must enter the background task"));
        let result = tokio::time::timeout(Duration::from_secs(1), &mut response).await;
        if result.is_err() {
            gate.release();
            let _ = response.await;
            base.registration_writes.settle().await;
            panic!("202 waited for background persistence: {class:?}");
        }
        let (response, phases) = result
            .expect("registration response must arrive before persistence")
            .expect("join registration request task");
        let actual = snapshot(
            response.expect("serve registration request"),
            StatusCode::ACCEPTED,
        )
        .await;
        if let Some(expected) = &expected {
            assert_eq!(&actual, expected, "{class:?}");
        } else {
            expected = Some(actual);
        }
        assert_eq!(address.letters(), before, "no write before barrier release");
        assert_eq!(
            phases
                .iter()
                .filter(|(p, _)| *p == "database_round_trip")
                .count(),
            1,
            "only ensure_writable may query on the response path: {class:?} {phases:?}"
        );
        gate.release();
        base.registration_writes.settle().await;
        assert_eq!(address.letters(), expected_letters(class), "{class:?}");
        addresses.push(address);
    }
}

#[tokio::test]
#[ignore = "requires dedicated PostgreSQL; fills all registration slots without polling rejected work"]
async fn registration_overflow_rejects_all_classes_with_identical_503() {
    let base = app(engine(1, vec![]));
    let recorder = metrilark_server::metrics::recorder_builder()
        .expect("build registration overflow metrics recorder")
        .build_recorder();
    let handle = recorder.handle();
    let _local = metrics::set_default_local_recorder(&recorder);
    let mut releases = Vec::new();
    for _ in 0..FAILURE_WRITE_LIMIT {
        let (release, blocked) = oneshot::channel();
        releases.push(release);
        base.registration_writes
            .try_submit(async move {
                blocked.await.expect("release occupied registration slot");
                Ok(())
            })
            .expect("occupy available registration write slot");
    }
    // A full registration pool must not touch recovery or login admission.
    base.recovery_writes
        .try_submit(async { Ok(()) })
        .expect("recovery admission is independent of registration");
    base.login_failures.submit(async { Ok(()) }).await;
    let (router, _) = http::router(base.clone());
    let mut expected = None;
    let mut addresses = Vec::new();
    for (index, class) in CLASSES.into_iter().enumerate() {
        let address = Address::new(class, &base).await;
        let before = address.letters();
        let response = tokio::time::timeout(
            Duration::from_secs(1),
            router.clone().oneshot(input(&address.email, index)),
        )
        .await
        .expect("overflow never waits inline")
        .expect("serve overflowing registration request");
        let actual = snapshot(response, StatusCode::SERVICE_UNAVAILABLE).await;
        assert_eq!(actual.0["retry-after"], "1");
        let body: serde_json::Value =
            serde_json::from_slice(&actual.1).expect("decode registration overflow JSON");
        assert_eq!(body["code"], "temporarily_unavailable");
        if let Some(expected) = &expected {
            assert_eq!(&actual, expected, "{class:?}");
        } else {
            expected = Some(actual);
        }
        assert_eq!(address.letters(), before, "rejected work never runs inline");
        addresses.push(address);
    }
    assert_eq!(
        metric_samples(&handle.render()),
        [r#"auth_registration_write_failures_total{code="overflow"} 4"#]
    );
    for release in releases {
        release
            .send(())
            .expect("release occupied registration write slot");
    }
    base.registration_writes.settle().await;
    base.recovery_writes.settle().await;
    base.login_failures.settle().await;
}

#[tokio::test]
#[ignore = "requires dedicated PostgreSQL; post-response pool failure"]
async fn background_error_keeps_202_and_counts_closed_code() {
    let recorder = metrilark_server::metrics::recorder_builder()
        .expect("build registration failure metrics recorder")
        .build_recorder();
    let handle = recorder.handle();
    let _local = metrics::set_default_local_recorder(&recorder);
    let base = app(engine(1, vec![]));
    let address = Address::new(Class::New, &base).await;
    let gate = base.registration_writes.pause_next();
    let (router, _) = http::router(base.clone());
    snapshot(
        router
            .oneshot(input(&address.email, 0))
            .await
            .expect("serve registration request before background failure"),
        StatusCode::ACCEPTED,
    )
    .await;
    gate.started().await;
    base.auth.close_pool_for_test().await;
    gate.release();
    base.registration_writes.settle().await;
    let rendered = handle.render();
    assert_eq!(
        metric_samples(&rendered),
        [r#"auth_registration_write_failures_total{code="error"} 1"#],
        "{rendered}"
    );
    assert!(!rendered.contains(&address.email));
    assert_eq!(address.letters(), serde_json::json!({}));
}
