use super::super::*;
use crate::journal::{
    AuthorizedTenant, BudgetSnapshot, Coverage, DurabilityMode, EnvKind, Step6Witness,
    TariffVersion, TimezoneState, WriteError, WriteOutput,
};
use crate::{
    SourceClass,
    fingerprint::{Key, Keyring},
    journal::fake::*,
    retry::{FixedJitter, RetryJitter},
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request},
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::time::Instant;
use tower::ServiceExt;
use uuid::Uuid;

pub const PUBLIC: &str = "mlk_prod_pk_00000000000000000000000000tsp03gg";
pub const BACKEND: &str = "mlk_prod_sk_00000000000000000000000000000000000000000002CZclj";
pub const ID: &str = "019a0015-0000-7000-8000-000000000001";
pub fn now() -> DateTime<Utc> {
    "2026-11-11T10:00:00Z".parse().expect("time")
}
pub fn ring() -> Keyring {
    Keyring::new(
        1,
        vec![Key {
            kid: 1,
            bytes: vec![1; 32].into(),
        }],
    )
    .expect("ring")
}
pub fn context() -> IngestContext {
    let coverage = Coverage {
        from: now() - Duration::days(365),
        until: now() + Duration::days(365),
    };
    IngestContext {
        cp_version: 1,
        cp_valid_until: coverage.until,
        ingest_paused_at: None,
        config_version: 42,
        coverage: coverage.clone(),
        settings: Default::default(),
        tariff_versions: vec![TariffVersion {
            effective_from: coverage.from,
            version: 3,
        }],
        timezone: TimezoneState {
            timezone: chrono_tz::UTC,
            floor_date: None,
            floor_day_start: None,
            effective_at: None,
            pending: None,
        },
        salts: vec![],
        budgets: BudgetSnapshot {
            coverage,
            available_record_bytes: usize::MAX,
            available_event_keys: 1000,
            available_business_keys: 1000,
            durability: DurabilityMode::Synchronous,
        },
        step6: Some(Step6Witness::Admitted {
            max_new_events: 100,
        }),
        current_kid: 1,
    }
}
pub fn resolved(source: SourceClass) -> Resolved {
    Resolved {
        tenant: AuthorizedTenant {
            organization_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
            environment_id: Uuid::from_u128(3),
            env_kind: EnvKind::Production,
            source_class: source,
            generation: 7,
        },
        key_channel: if source == SourceClass::PublicBrowser {
            KeyChannel::Public
        } else {
            KeyChannel::Backend
        },
        project_state: ProjectState::Active,
        organization_hold: false,
        ingest_paused_at: None,
        fetched_at: Instant::now(),
        fetched_at_utc: now(),
        plan: PlanEntitlements {
            quota: None,
            state: EntitlementState::Paid,
            ingest_allowed_from: Some(now() - Duration::days(1)),
            ingest_stops_at: None,
        },
        context: Arc::new(context()),
        budget_refusal: None,
        admission: Some(RequestAdmission::Admitted { max_events: 100 }),
        key_id: Uuid::from_u128(4),
        stale_until: None,
        not_after: None,
    }
}
pub struct Writer {
    pub journal: FakeJournal,
    pub calls: AtomicUsize,
    pub inputs: Mutex<Vec<WriteInput>>,
}
impl Writer {
    pub fn new() -> Self {
        Self {
            journal: FakeJournal::new(FakeClocks::new(now(), Instant::now())),
            calls: AtomicUsize::new(0),
            inputs: Mutex::new(vec![]),
        }
    }
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}
impl JournalWriter for Writer {
    async fn write(&self, input: WriteInput) -> Result<WriteOutput, WriteError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inputs.lock().expect("inputs").push(input.clone());
        self.journal.write(input).await
    }
}
pub struct Harness {
    pub bodies: Arc<super::super::body_budget::BodyBudget>,
    pub router: Router,
    pub writer: Arc<Writer>,
    pub control: Arc<fake::FakeControlPlane>,
    pub resolved: Resolved,
}
impl Harness {
    pub fn new(source: SourceClass) -> Self {
        Self::with(resolved(source))
    }
    /// Retry jitter is fixed at the class base value; the retry tests inject
    /// other sources explicitly.
    pub fn with(resolved: Resolved) -> Self {
        Self::with_jitter(resolved, FixedJitter::Center)
    }
    pub fn with_jitter(resolved: Resolved, jitter: impl RetryJitter + 'static) -> Self {
        let config = HttpConfig {
            retry_jitter: Arc::new(jitter),
            ..HttpConfig::default()
        };
        Self::with_config(resolved, config)
    }
    pub fn with_config(resolved: Resolved, mut config: HttpConfig) -> Self {
        let bodies = Arc::new(super::super::body_budget::BodyBudget::new(
            INFLIGHT_BODY_BYTES,
        ));
        config.test_body_budget = Some(bodies.clone());
        let writer = Arc::new(Writer::new());
        let control = Arc::new(fake::FakeControlPlane::new(
            now(),
            Lookup::Resolved(resolved.clone()),
        ));
        let router = ingest_router_with_config(writer.clone(), control.clone(), ring(), config)
            .expect("router");
        Self {
            bodies,
            router,
            writer,
            control,
            resolved,
        }
    }
    pub fn update(&self, resolved: Resolved) {
        self.control.set_lookup(Lookup::Resolved(resolved));
    }
    pub async fn send(&self, body: Value) -> (u16, HeaderMap, Value) {
        call(
            &self.router,
            request(self.resolved.tenant.source_class, body.to_string()),
        )
        .await
    }
}
pub fn event() -> Value {
    json!({"schema_version":1,"event_id":ID,"name":"purchase","occurred_at":now()})
}
pub fn request(source: SourceClass, body: impl Into<Body>) -> Request<Body> {
    let builder = Request::builder()
        .method("POST")
        .uri(EVENTS_PATH)
        .header("content-type", "application/json");
    let builder = if source == SourceClass::PublicBrowser {
        builder.header("x-metrilark-project", PUBLIC)
    } else {
        builder.header("authorization", format!("Bearer {BACKEND}"))
    };
    builder.body(body.into()).expect("request")
}
pub async fn call(router: &Router, request: Request<Body>) -> (u16, HeaderMap, Value) {
    let response = router.clone().oneshot(request).await.expect("response");
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("body");
    (
        status,
        headers,
        serde_json::from_slice(&bytes).expect("JSON"),
    )
}
/// Status, every header (sorted, raw bytes) and the exact body bytes.
pub type RawResponse = (u16, Vec<(String, Vec<u8>)>, Vec<u8>);
pub async fn call_raw(router: &Router, request: Request<Body>) -> RawResponse {
    let response = router.clone().oneshot(request).await.expect("response");
    let status = response.status().as_u16();
    let mut headers: Vec<_> = response
        .headers()
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().to_vec()))
        .collect();
    headers.sort();
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("body");
    (status, headers, body.to_vec())
}
