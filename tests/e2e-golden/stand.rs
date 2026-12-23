//! The ingestion side of the stand each case runs on: the budget sampler,
//! the ingestion router, and the global pace of the harness's sends.
use super::journal;
use super::wire;
use axum::Router;
use metrilark_ingestion::budget_sampler::{AuditThresholds, SamplerConfig, SamplerTimings};
use metrilark_ingestion::fingerprint::Keyring;
use metrilark_ingestion::http::{HttpConfig, ingest_router_with_config};
use metrilark_ingestion::journal_pg::PgJournalEngine;
use metrilark_ingestion::journal_runtime;
use metrilark_ingestion::pg_control::PgControl;
use metrilark_ingestion::pg_writer::{ExpectedEpoch, PgJournalWriter};
use sqlx::PgPool;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// `vectors/fingerprint.json`: kid 1 and its HMAC key.
const FINGERPRINT_KID: u8 = 1;
const FINGERPRINT_KEY_HEX: &str =
    "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
/// 1 TiB: the free-space estimate never reads as low.
const VOLUME_BYTES: &str = "1099511627776";
/// The budget sampler task and its stop signal.
pub type Sampler = (oneshot::Sender<()>, JoinHandle<Result<(), ()>>);

/// The per-instance global ceiling (ADR-0004: 600 events/s, burst 600).
/// Golden inputs model no rate limits, so the harness sends no faster than
/// one instance admits; the margin keeps a send off the exact edge.
const GLOBAL_EVENTS_PER_SEC: f64 = 600.0;
const GLOBAL_BURST: Duration = Duration::from_millis(900);

/// When the harness's own events would have drained from the global bucket.
pub struct GlobalPace {
    drained_at: Instant,
}

impl GlobalPace {
    pub fn new() -> Self {
        Self {
            drained_at: Instant::now(),
        }
    }

    /// Waits until `events` more fit the burst, then books them.
    pub async fn admit(&mut self, events: usize) {
        let now = Instant::now();
        let booked = self.drained_at.max(now)
            + Duration::from_secs_f64(events as f64 / GLOBAL_EVENTS_PER_SEC);
        let wait = booked
            .saturating_duration_since(now)
            .saturating_sub(GLOBAL_BURST);
        self.drained_at = booked;
        tokio::time::sleep(wait).await;
    }
}

pub fn start_sampler(
    journal_url: &str,
    journal_db: &str,
    control: PgPool,
) -> (oneshot::Sender<()>, JoinHandle<Result<(), ()>>) {
    let config = SamplerConfig::new("e2e-golden", Some(VOLUME_BYTES))
        .expect("sampler config")
        .with_test_overrides(
            SamplerTimings {
                cycle: Duration::from_millis(100),
                key_refresh: Duration::from_secs(1),
                closed_key_every: Duration::from_secs(1),
                audit_every: Duration::from_secs(60),
            },
            metrilark_ingestion::budget_sampler::CYCLE_ROWS,
            metrilark_ingestion::budget_sampler::CYCLE_BYTES,
            AuditThresholds {
                mismatch_permille: 200,
                min_compare_bytes: 1 << 30,
            },
        )
        .expect("sampler overrides");
    let options = journal::options(journal_url, "budget_sampler", journal_db);
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(journal_runtime::sampler(
        options,
        config,
        control,
        std::sync::Arc::default(),
        async move {
            let _ = stopped.await;
            "shutdown"
        },
    ));
    (stop, task)
}

pub fn ingest_router(journal: PgPool, control: PgPool) -> Router {
    let engine = PgJournalEngine::new(journal.clone());
    let writer = Arc::new(PgJournalWriter::pending_checked(
        engine,
        ExpectedEpoch::DevelopmentUnchecked,
    ));
    let key: Vec<u8> = (0..FINGERPRINT_KEY_HEX.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&FINGERPRINT_KEY_HEX[i..i + 2], 16).expect("hex"))
        .collect();
    let keyring =
        Keyring::from_ring(FINGERPRINT_KID, vec![(FINGERPRINT_KID, key)]).expect("keyring");
    let adapter = Arc::new(
        PgControl::new(control, journal, keyring.current_kid())
            .with_local_delta(writer.local_delta()),
    );
    let config = HttpConfig {
        trusted_proxies: vec![wire::PROXY.ip()],
        ..HttpConfig::default()
    };
    ingest_router_with_config(writer, adapter, keyring, config).expect("ingest router")
}
