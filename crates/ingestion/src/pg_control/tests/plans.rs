use super::{
    advance,
    fakes::{Reply, Rig},
    secs,
};
use crate::http::tests::recorder::CounterLog;
use crate::{
    fingerprint::{Key, Keyring},
    http::*,
    journal::*,
};
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::sync::Arc;
use tower::ServiceExt;

/// Exercise the row decoder's failure through the same core and HTTP gates
/// as a failed primary read, including a record beyond stale-if-error.
#[tokio::test]
#[ignore = "needs the CP fixture of ingest_real_path.py or the integration step"]
async fn malformed_plan_rows_keep_their_http_refusal_reason() {
    use super::super::{engine::ControlCore, rows::Plan, source::*};
    use super::fakes::{LIMITS, TokioClock, open_budget_source};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct DecodedPlan {
        rows: Arc<Vec<sqlx::postgres::PgRow>>,
        healthy: AtomicBool,
        record: Resolved,
    }
    impl RecordLoader for Arc<DecodedPlan> {
        async fn load(
            &self,
            _: &Credential,
            _: tokio::time::Instant,
            now: chrono::DateTime<chrono::Utc>,
            _: &LoadProgress,
        ) -> Result<Resolved, LoadError> {
            if !self.healthy.load(Ordering::SeqCst) {
                Plan::read(&self.rows, now)?;
                panic!("malformed plan must not decode");
            }
            Ok(self.record.clone())
        }
    }
    let (pool, _world) = match std::env::var("METRILARK_REAL_CONTROL_URL") {
        Ok(url) => (
            PgPoolOptions::new()
                .connect(&url)
                .await
                .expect("CP fixture"),
            None,
        ),
        Err(_) => {
            let world = crate::salt::tests::fixture::World::new().await;
            (world.admin.clone(), Some(world))
        }
    };
    // The first row has a mistyped version; the second reaches entitlements
    // decoding with a missing column. Both are successful SQL reads.
    let mut malformed = Vec::new();
    for sql in [
        "SELECT 'broken'::text AS version, now() AS effective_from",
        "SELECT 1::integer AS version, '2026-01-01T00:00:00Z'::timestamptz AS effective_from",
    ] {
        malformed.push(Arc::new(
            sqlx::query(sql).fetch_all(&pool).await.expect("rows"),
        ));
    }
    pool.close().await;
    tokio::time::pause();
    let credential = Credential::new(KeyChannel::Public, EnvKind::Production, PUBLIC.into());
    for rows in malformed {
        for stale in [false, true] {
            let rig = Rig::limited(1, 0);
            let record = super::resolved(rig.core.lookup(&credential).await);
            let loader = Arc::new(DecodedPlan {
                rows: rows.clone(),
                healthy: AtomicBool::new(stale),
                record,
            });
            let core = ControlCore::new(
                loader.clone(),
                open_budget_source(),
                TokioClock::new(),
                LIMITS,
            );
            if stale {
                assert!(matches!(
                    core.lookup(&credential).await,
                    Lookup::Resolved(_)
                ));
                advance(secs(360)).await;
                loader.healthy.store(false, Ordering::SeqCst);
            }
            let recorder = CounterLog::default();
            let _local = metrics::set_default_local_recorder(&recorder);
            let keys = Keyring::new(
                1,
                vec![Key {
                    kid: 1,
                    bytes: vec![1; 32].into(),
                }],
            )
            .expect("keys");
            let app = ingest_router(Arc::new(NoWriter), Arc::new(core), keys).expect("router");
            let response = app
                .oneshot(
                    Request::post(EVENTS_PATH)
                        .header("content-type", "application/json")
                        .header("x-metrilark-project", PUBLIC)
                        .body(Body::from("{}"))
                        .expect("request"),
                )
                .await
                .expect("response");
            assert_eq!(response.status(), 503);
            assert!(
                ["4", "5", "6"]
                    .contains(&response.headers()["retry-after"].to_str().expect("header"))
            );
            let reason = if stale {
                "stale_if_error_plan"
            } else {
                "plan_cache_missing"
            };
            assert_eq!(
                recorder.total(
                    "ingest_responses_total",
                    &[("status", "503"), ("reason", reason),]
                ),
                1,
                "{}",
                recorder.text()
            );
        }
    }
}

struct NoWriter;
impl JournalWriter for NoWriter {
    async fn write(&self, _: WriteInput) -> Result<WriteOutput, WriteError> {
        panic!("plan refusal must precede journal write")
    }
}
const PUBLIC: &str = "mlk_prod_pk_00000000000000000000000000tsp03gg";

#[tokio::test(start_paused = true)]
async fn plan_read_outage_has_its_own_reason_header_and_backoff() {
    for (age, reason, reply) in [
        (None, "plan_cache_missing", Reply::PlanFail),
        (Some(360), "stale_if_error_plan", Reply::PlanFail),
        (None, "plan_cache_missing", Reply::PlanHang),
        (Some(360), "stale_if_error_plan", Reply::PlanHang),
    ] {
        let rig = Rig::limited(1, 0);
        let credential = Credential::new(
            KeyChannel::Public,
            EnvKind::Production,
            PUBLIC.to_owned().into(),
        );
        if let Some(age) = age {
            assert!(matches!(
                rig.core.lookup(&credential).await,
                Lookup::Resolved(_)
            ));
            advance(secs(age)).await;
        }
        rig.loader.set(reply);
        struct Adapter(Arc<Rig>);
        impl ControlPlane for Adapter {
            async fn lookup(&self, c: &Credential) -> Lookup {
                self.0.core.lookup(c).await
            }
            fn now(&self) -> chrono::DateTime<chrono::Utc> {
                self.0.now()
            }
        }
        let recorder = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&recorder);
        let keys = Keyring::new(
            1,
            vec![Key {
                kid: 1,
                bytes: vec![1; 32].into(),
            }],
        )
        .expect("keys");
        let app = ingest_router(Arc::new(NoWriter), Arc::new(Adapter(rig.clone())), keys)
            .expect("router");
        for _ in 0..2 {
            let response = app
                .clone()
                .oneshot(
                    Request::post(EVENTS_PATH)
                        .header("content-type", "application/json")
                        .header("x-metrilark-project", PUBLIC)
                        .body(Body::from("{}"))
                        .expect("request"),
                )
                .await
                .expect("response");
            assert_eq!(response.status(), 503);
            assert!(
                ["4", "5", "6"]
                    .contains(&response.headers()["retry-after"].to_str().expect("header"))
            );
            let body: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.expect("body"))
                    .expect("json");
            assert_eq!(body["code"], "temporarily_unavailable");
        }
        assert_eq!(
            recorder.total(
                "ingest_responses_total",
                &[("status", "503"), ("reason", reason)]
            ),
            2,
            "{}",
            recorder.text()
        );
    }
}

#[tokio::test(start_paused = true)]
async fn plan_outage_preserves_auth_expiry_and_the_original_stale_deadline() {
    for channel in [KeyChannel::Public, KeyChannel::Backend] {
        let rig = Rig::limited(1, 0);
        let key = super::credential(channel, 7);
        assert!(matches!(rig.core.lookup(&key).await, Lookup::Resolved(_)));
        rig.loader.set(Reply::PlanFail);
        advance(secs(60)).await;
        if channel == KeyChannel::Backend {
            assert!(matches!(rig.core.lookup(&key).await, Lookup::Expired));
            assert!(matches!(rig.core.refresh(&key).await, Lookup::Expired));
        } else {
            let stale = super::resolved(rig.core.lookup(&key).await);
            advance(secs(299)).await;
            assert_eq!(
                super::resolved(rig.core.lookup(&key).await).fetched_at,
                stale.fetched_at
            );
            advance(secs(1)).await;
            assert!(matches!(
                rig.core.lookup(&key).await,
                Lookup::PlanUnavailable { stale: true }
            ));
            assert!(matches!(
                rig.core.refresh(&key).await,
                Lookup::PlanUnavailable { stale: true }
            ));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn plan_expiry_uses_both_clocks_and_hard_auth_deadlines_win() {
    for (elapsed, utc_step) in [(360, -1), (359, 1)] {
        let rig = Rig::limited(1, 0);
        let key = super::public(8);
        rig.core.lookup(&key).await;
        rig.loader.set(Reply::PlanFail);
        advance(secs(elapsed)).await;
        rig.clock.step(chrono::Duration::seconds(utc_step));
        assert!(matches!(
            rig.core.lookup(&key).await,
            Lookup::PlanUnavailable { stale: true }
        ));
        assert!(matches!(
            rig.core.refresh(&key).await,
            Lookup::PlanUnavailable { stale: true }
        ));
    }
    let rig = Rig::limited(1, 0);
    let key = super::public(9);
    rig.loader
        .shape(|r| r.not_after = Some(r.fetched_at_utc + chrono::Duration::seconds(90)));
    rig.core.lookup(&key).await;
    advance(secs(90)).await;
    rig.loader.set(Reply::PlanFail);
    assert!(matches!(rig.core.lookup(&key).await, Lookup::Expired));
}

#[tokio::test]
async fn an_unreachable_plan_query_is_typed_after_the_key_boundary() {
    let pool = PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(20))
        .connect_lazy_with(PgConnectOptions::new().host("127.0.0.1").port(1));
    let loader = super::super::PgLoader {
        pool,
        current_kid: 1,
        salt_storage: Arc::new(super::super::salt_storage::SaltStorage::default()),
    };
    assert!(matches!(
        loader.plan(uuid::Uuid::nil(), chrono::Utc::now()).await,
        Err(super::super::source::LoadError::PlanUnavailable)
    ));
}

#[tokio::test(start_paused = true)]
async fn an_evicted_plan_is_missing_without_overriding_backend_or_hard_auth_expiry() {
    let rig = Rig::limited(1, 0);
    let key = super::public(10);
    rig.core.lookup(&key).await;
    advance(secs(120)).await;
    rig.core.evict_records();
    rig.loader.set(Reply::PlanFail);
    for _ in 0..2 {
        assert!(matches!(
            rig.core.lookup(&key).await,
            Lookup::PlanUnavailable { stale: false }
        ));
    }
}
