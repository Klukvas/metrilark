//! Real HTTP registration, fresh budgets, three address classes (SEC-12).
//! Run alone on the disposable auth_ci/get-safety PostgreSQL fixture, without a
//! mail worker. METRILARK_AUTH_TEST_PG_PORT and METRILARK_AUTH_TEST_PG_DATABASE
//! select that fixture; psql must be on PATH. SQLX_OFFLINE=true uses cached SQL.
use super::{
    tests::{app, engine, request},
    timing_tests::fixture_json,
};
use crate::http;
use axum::{body::to_bytes, http::StatusCode};
use std::time::{Duration, Instant};
use tower::ServiceExt;

const WARMUP: usize = 10;
const SAMPLES: usize = 200;
const CLASS_NAMES: [&str; 3] = ["existing", "held", "new"];
/// ADR-0003 "Проверка": the p95 gap between address classes stays below this.
const MAX_P95_DELTA_MS: f64 = 10.0;

struct Fixtures(String);
impl Fixtures {
    fn new() -> Self {
        // The local part may hold 64 characters (`EmailForms::parse`): 33 here
        // plus `-existing-209` stays well inside it.
        let fixtures = Self(format!(
            "reg-profile-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..20]
        ));
        // Registration never reads the password, so a dummy stored secret avoids
        // unrelated Argon2 work during setup. All writes precede warmup.
        let count = fixture_json(
            &format!(
                r#"WITH owners AS (
                    INSERT INTO public."user" (email,email_canonical)
                    SELECT address,address FROM (
                        SELECT :'email'||'-'||kind||'-'||n||'@example.test' AS address
                        FROM generate_series(0,{last}) n, unnest(ARRAY['existing','held']) kind
                    ) addresses RETURNING id,email_canonical
                ), credentials AS (
                    INSERT INTO public.authenticator (user_id,kind,secret,pepper_kid)
                    SELECT id,'password','unused-registration-profile-password',1 FROM owners
                    RETURNING id
                ), holds AS (
                    INSERT INTO public.registry_hold (registry_seq,kind,user_id)
                    SELECT hashtextextended(email_canonical,10422) & 9223372036854775807,'user',id
                    FROM owners WHERE email_canonical LIKE :'email'||'-held-%'
                    RETURNING registry_seq
                ) SELECT json_build_array((SELECT count(*) FROM credentials),(SELECT count(*) FROM holds));"#,
                last = WARMUP + SAMPLES - 1,
            ),
            &fixtures.0,
        );
        let samples = WARMUP + SAMPLES;
        assert_eq!(count, serde_json::json!([2 * samples, samples]));
        fixtures
    }
    fn email(&self, iteration: usize, class: usize) -> String {
        format!("{}-{}-{iteration}@example.test", self.0, CLASS_NAMES[class])
    }
}
impl Drop for Fixtures {
    fn drop(&mut self) {
        // auth_ci later starts a worker on this database. Cancel only this run's
        // letters and holds, outside the samples, including when an assertion unwinds.
        let cleanup = std::panic::catch_unwind(|| {
            fixture_json(
                r#"UPDATE public.notification_outbox SET state='cancelled'
                WHERE state IN ('pending','deferred','sending')
                AND (recipient LIKE :'email'||'-%@example.test'
                    OR user_id IN (SELECT id FROM public."user"
                        WHERE email_canonical LIKE :'email'||'-%@example.test'));
                UPDATE public.registry_hold SET voided_at=now()
                WHERE confirmed_at IS NULL AND voided_at IS NULL AND user_id IN
                    (SELECT id FROM public."user" WHERE email_canonical LIKE :'email'||'-%@example.test');
                SELECT to_json(true);"#,
                &self.0,
            )
        });
        if let Err(error) = cleanup {
            if std::thread::panicking() {
                eprintln!("registration profile fixture cleanup failed during unwind");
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
async fn registration_cost_profile() {
    let fixtures = Fixtures::new();
    let base = app(engine(1, vec![]));
    let (router, _) = http::router(base.clone());
    let mut totals: [Vec<f64>; 3] = Default::default();
    let mut expected_response = None;
    for iteration in 0..WARMUP + SAMPLES {
        // Rotate each triple's order to balance drift. Each request has its own
        // address and /24 prefix, so no class exhausts a rate or mail budget.
        for step in 0..3 {
            let class = (iteration + step) % 3;
            let mut input = request(
                "/api/auth/register",
                serde_json::json!({"email":fixtures.email(iteration, class)}),
            );
            let index = iteration * 3 + class;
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
            let response = router.clone().oneshot(input).await.unwrap();
            let status = response.status();
            let headers = response.headers().clone();
            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
            let total = start.elapsed();
            assert_eq!(status, StatusCode::ACCEPTED);
            assert!(headers.get("set-cookie").is_none());
            let response = (headers, bytes);
            if let Some(expected) = &expected_response {
                assert_eq!(&response, expected, "class={class} iteration={iteration}");
            } else {
                expected_response = Some(response);
            }
            if iteration >= WARMUP {
                totals[class].push(total.as_secs_f64() * 1000.);
            }
            // Finish each transaction after stopping the clock: it must neither
            // overlap the next sample nor saturate the bounded admission pool.
            base.registration_writes.settle().await;
            tokio::time::sleep(Duration::from_millis(70)).await;
        }
    }
    // After the clock: every class took its own branch, so the samples compare
    // the owner, held-owner and new-address paths and not one path three times.
    let letters = fixture_json(
        r#"WITH existing AS (SELECT id FROM public."user"
                WHERE email_canonical LIKE :'email'||'-existing-%@example.test'),
            held AS (SELECT id FROM public."user"
                WHERE email_canonical LIKE :'email'||'-held-%@example.test')
        SELECT json_build_array(
            (SELECT count(*) FROM public.notification_outbox
                WHERE user_id IN (SELECT id FROM existing) AND kind='registration.exists'),
            (SELECT count(*) FROM public.notification_outbox
                WHERE user_id IN (SELECT id FROM existing) AND kind<>'registration.exists'),
            (SELECT count(*) FROM public.notification_outbox
                WHERE user_id IN (SELECT id FROM held)
                OR recipient LIKE :'email'||'-held-%@example.test'),
            (SELECT count(*) FROM public.notification_outbox
                WHERE recipient LIKE :'email'||'-new-%@example.test' AND kind='registration'),
            (SELECT count(*) FROM public.notification_outbox
                WHERE recipient LIKE :'email'||'-new-%@example.test' AND kind<>'registration'));"#,
        &fixtures.0,
    );
    let requests = WARMUP + SAMPLES;
    assert_eq!(letters, serde_json::json!([requests, 0, 0, requests, 0]));
    drop(fixtures);
    for (class, values) in totals.iter_mut().enumerate() {
        assert_eq!(values.len(), SAMPLES);
        eprintln!(
            "REGISTRATION_PROFILE class={} n={} p50_ms={:.3} p95_ms={:.3}",
            CLASS_NAMES[class],
            values.len(),
            percentile(values, 50),
            percentile(values, 95)
        );
    }
    let p95: Vec<f64> = totals.iter_mut().map(|v| percentile(v, 95)).collect();
    let spread =
        p95.iter().cloned().fold(f64::MIN, f64::max) - p95.iter().cloned().fold(f64::MAX, f64::min);
    eprintln!("REGISTRATION_DELTA p=95 max_minus_min_ms={spread:.3}");
    assert!(
        spread < MAX_P95_DELTA_MS,
        "p95 spread {spread:.3} ms across address classes: {p95:?}"
    );
}
