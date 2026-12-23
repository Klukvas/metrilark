//! Diagnostic only: real HTTP recovery, fresh budgets, no timing acceptance gate.
//! Run alone on the disposable auth_ci/get-safety PostgreSQL fixture, without a
//! mail worker. METRILARK_AUTH_TEST_PG_PORT and METRILARK_AUTH_TEST_PG_DATABASE
//! select that fixture; psql must be on PATH. SQLX_OFFLINE=true uses cached SQL.
use super::{
    tests::{app, engine, request},
    timing_tests::fixture_json,
};
use crate::http;
use axum::{body::to_bytes, http::StatusCode};
use metrilark_storage::auth::timing;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use tower::ServiceExt;

const WARMUP: usize = 10;
const SAMPLES: usize = 200;
pub(super) const PHASES: [&str; 5] = [
    "recovery_parse",
    "recovery_rate",
    "recovery_writable",
    "recovery_mac",
    "recovery_admission",
];

struct Fixtures(String);
impl Fixtures {
    fn new() -> Self {
        let fixtures = Self(format!(
            "recovery-profile-{}",
            uuid::Uuid::new_v4().simple()
        ));
        // All fixture writes precede warmup. Recovery never reads the password,
        // so a dummy stored secret avoids unrelated Argon2 work during setup.
        let count = fixture_json(
            &format!(
                r#"WITH owners AS (
                    INSERT INTO public."user" (email,email_canonical)
                    SELECT address,address FROM (
                        SELECT :'email'||'-existing-'||n||'@example.test' AS address
                        FROM generate_series(0,{last}) n
                    ) addresses RETURNING id
                ), credentials AS (
                    INSERT INTO public.authenticator (user_id,kind,secret,pepper_kid)
                    SELECT id,'password','unused-recovery-profile-password',1 FROM owners
                    RETURNING id
                ) SELECT to_json(count(*)) FROM credentials;"#,
                last = WARMUP + SAMPLES - 1,
            ),
            &fixtures.0,
        );
        assert_eq!(count, WARMUP + SAMPLES);
        fixtures
    }
    fn email(&self, iteration: usize, class: usize) -> String {
        format!(
            "{}-{}-{iteration}@example.test",
            self.0,
            ["existing", "absent"][class]
        )
    }
}
impl Drop for Fixtures {
    fn drop(&mut self) {
        // auth_ci later starts a worker on this database. Cancel only this run's
        // letters, outside the samples, including when an assertion unwinds.
        let cleanup = std::panic::catch_unwind(|| {
            fixture_json(
                r#"UPDATE public.notification_outbox SET state='cancelled'
                WHERE kind='recovery' AND state IN ('pending','deferred','sending')
                AND user_id IN (SELECT id FROM public."user"
                    WHERE email_canonical LIKE :'email'||'-existing-%@example.test');
                SELECT to_json(true);"#,
                &self.0,
            )
        });
        if let Err(error) = cleanup {
            if std::thread::panicking() {
                eprintln!("recovery profile fixture cleanup failed during unwind");
            } else {
                std::panic::resume_unwind(error);
            }
        }
    }
}

fn percentile(values: &mut [f64], p: usize) -> f64 {
    values.sort_by(f64::total_cmp);
    values[(values.len() * p).div_ceil(100) - 1]
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL, no mail worker; N=200 per class"]
async fn recovery_cost_profile() {
    let fixtures = Fixtures::new();
    let timing = timing::Timing::enabled();
    let base = app(engine(1, vec![]));
    let base = http::App {
        auth: base.auth.with_timing(timing.clone()),
        ..base
    };
    let (router, _) = http::router(base.clone());
    let mut observations: [BTreeMap<&str, Vec<f64>>; 2] = Default::default();
    let mut expected_response = None;
    for iteration in 0..WARMUP + SAMPLES {
        // Reverse each pair's order to balance drift. Each request has its own
        // address and /24 prefix, so neither class exhausts a rate/mail budget.
        for class in [iteration % 2, 1 - iteration % 2] {
            let mut input = request(
                "/api/auth/recovery",
                serde_json::json!({"email":fixtures.email(iteration, class)}),
            );
            let index = iteration * 2 + class;
            input.extensions_mut().insert(axum::extract::ConnectInfo(
                format!("10.{}.{}.1:12345", index / 256, index % 256)
                    .parse::<std::net::SocketAddr>()
                    .unwrap(),
            ));
            input.headers_mut().insert(
                "x-request-id",
                "11111111-1111-4111-8111-111111111111".parse().unwrap(),
            );
            let start = Instant::now();
            let (response, phases) = timing.collect(router.clone().oneshot(input)).await;
            let response = response.unwrap();
            let status = response.status();
            let headers = response.headers().clone();
            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
            let total = start.elapsed();
            assert_eq!(status, StatusCode::ACCEPTED);
            assert!(headers.get("set-cookie").is_none());
            assert!(headers.get("retry-after").is_none());
            let response = (headers, bytes);
            if let Some(expected) = &expected_response {
                assert_eq!(&response, expected, "class={class} iteration={iteration}");
            } else {
                expected_response = Some(response);
            }
            assert_eq!(
                phases.len(),
                PHASES.len(),
                "background phases leaked: {phases:?}"
            );
            let mut accounted = Duration::ZERO;
            for phase in PHASES {
                let durations: Vec<_> = phases
                    .iter()
                    .filter(|(name, _)| *name == phase)
                    .map(|(_, elapsed)| *elapsed)
                    .collect();
                assert_eq!(
                    durations.len(),
                    1,
                    "missing/duplicate hook: class={class} phase={phase}"
                );
                let elapsed: Duration = durations.into_iter().sum();
                accounted += elapsed;
                if iteration >= WARMUP {
                    observations[class]
                        .entry(phase)
                        .or_default()
                        .push(elapsed.as_secs_f64() * 1000.);
                }
            }
            if iteration >= WARMUP {
                for (phase, elapsed) in [
                    ("total", total),
                    // Middleware, JSON and hook overhead; background work is excluded.
                    ("unprofiled", total.saturating_sub(accounted)),
                ] {
                    observations[class]
                        .entry(phase)
                        .or_default()
                        .push(elapsed.as_secs_f64() * 1000.);
                }
            }
            // Finish each transaction after stopping the clock. It must neither
            // overlap the next sample nor saturate the bounded admission pool.
            base.recovery_writes.settle().await;
            tokio::time::sleep(Duration::from_millis(70)).await;
        }
        if iteration % 50 == 0 {
            eprintln!("recovery profile progress {iteration}/{}", WARMUP + SAMPLES);
        }
    }
    // Ensure the measured existing class really queued one letter per request,
    // and no worker minted tokens or consumed the queue during measurement.
    let state = fixture_json(
        r#"WITH owners AS (SELECT id FROM public."user"
            WHERE email_canonical LIKE :'email'||'-existing-%@example.test')
        SELECT json_build_array(
            (SELECT count(*) FROM public.notification_outbox
                WHERE user_id IN (SELECT id FROM owners) AND kind='recovery'),
            (SELECT count(*) FROM public.notification_outbox
                WHERE user_id IN (SELECT id FROM owners) AND kind='recovery' AND state='pending'),
            (SELECT count(*) FROM public.one_time_token WHERE user_id IN (SELECT id FROM owners)),
            (SELECT count(*) FROM public."user"
                WHERE email_canonical LIKE :'email'||'-absent-%@example.test'));"#,
        &fixtures.0,
    );
    assert_eq!(
        state,
        serde_json::json!([WARMUP + SAMPLES, WARMUP + SAMPLES, 0, 0])
    );
    drop(fixtures);
    for (class, samples) in observations.iter_mut().enumerate() {
        for (phase, values) in samples {
            assert_eq!(values.len(), SAMPLES);
            let p50 = percentile(values, 50);
            let p95 = percentile(values, 95);
            eprintln!(
                "RECOVERY_PROFILE class={} phase={phase} n={} p50_ms={p50:.3} p95_ms={p95:.3}",
                ["existing", "absent"][class],
                values.len()
            );
        }
    }
    for phase in ["total", "unprofiled"].into_iter().chain(PHASES) {
        for p in [50, 95] {
            let existing = percentile(observations[0].get_mut(phase).unwrap(), p);
            let absent = percentile(observations[1].get_mut(phase).unwrap(), p);
            eprintln!(
                "RECOVERY_DELTA phase={phase} p={p} existing_minus_absent_ms={:.3}",
                existing - absent
            );
        }
    }
}
