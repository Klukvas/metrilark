//! A direct cold record-loader measurement, and paired HTTP diagnostics.
//!
//! Only the direct loader's p95 gates MIN_READ. HTTP timing includes other
//! work and its cold-minus-hot difference is diagnostic. "Cold" means no
//! record cache, not a PostgreSQL disk cache; setup is outside each interval.
use super::fixture::{
    Ingest, Scenario, Tenant, control_options, event_id, journal_admin, journal_payloads,
};
use super::http::Key;
use super::{event, send};
use metrilark_ingestion::{http::KeyChannel, journal::EnvKind, pg_control::PgControl};
use sqlx::postgres::PgPoolOptions;
use std::io::Write;
use std::time::Instant;

const SAMPLES: usize = 30;

struct Distribution {
    p50: f64,
    p95: f64,
    max: f64,
}

impl Distribution {
    fn of(samples: &[f64]) -> Self {
        let mut sorted = samples.to_vec();
        sorted.sort_by(f64::total_cmp);
        Self {
            p50: sorted[(sorted.len() * 50).div_ceil(100) - 1],
            p95: sorted[(sorted.len() * 95).div_ceil(100) - 1],
            max: *sorted.last().expect("nonempty measurement"),
        }
    }

    fn print(&self, label: &str) {
        // Bypass libtest's success-output capture so the strict Python runner
        // always records the measurement, including without --nocapture.
        writeln!(
            std::io::stdout().lock(),
            "real-path-cp-read: {label}, n={SAMPLES}, p50={:.3} ms p95={:.3} ms max={:.3} ms",
            self.p50,
            self.p95,
            self.max
        )
        .expect("write control-plane measurement");
    }
}

fn lookups(ingest: &Ingest, result: &str) -> f64 {
    ingest
        .metric(&["ingest_cp_lookup_total{", "channel=\"backend\"", result])
        .unwrap_or(0.0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/ingest_real_path.py"]
async fn cold_record_load_fits_min_read_on_the_real_control_plane() {
    let _time = Scenario::new("cold_record_load_fits_min_read_on_the_real_control_plane");
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect_with(control_options("cp_ingest"))
        .await
        .expect("CP pool");
    // No budget lookup is called by the direct loader hook.
    let control = PgControl::new(pool.clone(), pool.clone(), 1);
    let mut cold = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let tenant = Tenant::new().await;
        let (record, elapsed) = control
            .load_record_for_test(
                KeyChannel::Backend,
                EnvKind::Production,
                &tenant.backend_secret,
            )
            .await
            .expect("real record load");
        cold.push(elapsed.as_secs_f64() * 1000.0);
        assert_eq!(record.tenant.project_id, tenant.project);
        assert_eq!(record.tenant.environment_id, tenant.environment);
        assert!(matches!(
            record.plan.state,
            metrilark_ingestion::http::EntitlementState::Trial {
                trial_eligible: true
            }
        ));
        assert!(!record.context.salts.is_empty());
    }
    let measured = Distribution::of(&cold);
    measured.print("direct cold Pg record load (local CP, no WireGuard)");
    let min_read_ms = PgControl::MIN_READ_FOR_TEST.as_secs_f64() * 1000.0;
    assert!(
        measured.p95 < min_read_ms,
        "record-load p95 {:.3} ms >= MIN_READ {min_read_ms} ms",
        measured.p95
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/ingest_real_path.py"]
async fn paired_cold_and_hot_http_reads_are_diagnostic() {
    let _time = Scenario::new("paired_cold_and_hot_http_reads_are_diagnostic");
    let ingest = Ingest::start(None).await;
    let journal = journal_admin().await;
    let mut cold = Vec::with_capacity(SAMPLES);
    let mut hot = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let tenant = Tenant::new().await;
        tenant.pause().await;
        let id = event_id("cold-read");
        let body = event(&id, "purchase");
        let loaded_before = lookups(&ingest, "result=\"loaded\"");
        let hits_before = lookups(&ingest, "result=\"hit\"");

        let started = Instant::now();
        let first = send(&ingest, Key::Backend(&tenant.backend_secret), body.clone()).await;
        cold.push(started.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(first.status, 429, "{}", first.body);
        assert_eq!(first.retry_after.as_deref(), Some("300"));
        assert_eq!(
            lookups(&ingest, "result=\"loaded\""),
            loaded_before + 1.0,
            "one real primary load on each new key"
        );
        assert_eq!(lookups(&ingest, "result=\"hit\""), hits_before);

        let started = Instant::now();
        let repeated = send(&ingest, Key::Backend(&tenant.backend_secret), body).await;
        hot.push(started.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(repeated.status, 429, "{}", repeated.body);
        assert_eq!(repeated.retry_after.as_deref(), Some("300"));
        assert_eq!(lookups(&ingest, "result=\"loaded\""), loaded_before + 1.0);
        assert_eq!(
            lookups(&ingest, "result=\"hit\""),
            hits_before + 1.0,
            "paired hot request reads the record cache"
        );
        assert!(
            journal_payloads(&journal, &id).await.is_empty(),
            "neither interval includes a writer COMMIT"
        );
    }
    let upper_bound = Distribution::of(&cold);
    upper_bound.print("cold HTTP upper bound for one real record load (local CP, no WireGuard)");
    Distribution::of(&hot).print("paired hot HTTP baseline");
    let incremental: Vec<f64> = cold
        .iter()
        .zip(&hot)
        .map(|(cold, hot)| cold - hot)
        .collect();
    let load_estimate = Distribution::of(&incremental);
    load_estimate.print("paired cold-minus-hot estimate (signed, unclamped)");
}
