//! K2: saturated report queue must not push ingest latency past the operations
//! SLO bound (p95 ≤ 200 ms server-side). In-process: ReportQueue holders +
//! `metrilark-ingestion` router with test-hooks fakes.

use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use chrono::{Duration as ChronoDuration, Utc};
use metrilark_ingestion::{
    SourceClass,
    fingerprint::{Key, Keyring},
    http::{
        EVENTS_PATH, EntitlementState, KeyChannel, Lookup, PlanEntitlements, ProjectState,
        RequestAdmission, Resolved, fake::FakeControlPlane, ingest_router,
    },
    journal::{
        AuthorizedTenant, BudgetSnapshot, Coverage, DurabilityMode, EnvKind, IngestContext,
        JournalWriter, Step6Witness, TariffVersion, TimezoneState, WriteError, WriteInput,
        WriteOutput,
        fake::{FakeClocks, FakeJournal},
    },
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::time::Instant as TokioInstant;
use tower::ServiceExt;
use uuid::Uuid;

/// Operations README: ingest p95 ≤ 200 ms. In-process fake journal is far under;
/// bound catches cross-talk if report saturation blocked the runtime unfairly.
const INGEST_LATENCY_BOUND: Duration = Duration::from_millis(200);

const BACKEND: &str = "mlk_prod_sk_00000000000000000000000000000000000000000002CZclj";

fn now() -> chrono::DateTime<Utc> {
    "2026-11-11T10:00:00Z".parse().expect("time")
}

fn ring() -> Keyring {
    Keyring::new(
        1,
        vec![Key {
            kid: 1,
            bytes: vec![1; 32].into(),
        }],
    )
    .expect("ring")
}

fn resolved() -> Resolved {
    let coverage = Coverage {
        from: now() - ChronoDuration::days(365),
        until: now() + ChronoDuration::days(365),
    };
    let context = IngestContext {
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
            coverage: coverage.clone(),
            available_record_bytes: usize::MAX,
            available_event_keys: 1000,
            available_business_keys: 1000,
            durability: DurabilityMode::Synchronous,
        },
        step6: Some(Step6Witness::Admitted {
            max_new_events: 100,
        }),
        current_kid: 1,
    };
    Resolved {
        tenant: AuthorizedTenant {
            organization_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
            environment_id: Uuid::from_u128(3),
            env_kind: EnvKind::Production,
            source_class: SourceClass::TrustedServer,
            generation: 7,
        },
        key_channel: KeyChannel::Backend,
        project_state: ProjectState::Active,
        organization_hold: false,
        ingest_paused_at: None,
        fetched_at: TokioInstant::now(),
        fetched_at_utc: now(),
        plan: PlanEntitlements {
            quota: None,
            state: EntitlementState::Paid,
            ingest_allowed_from: Some(now() - ChronoDuration::days(1)),
            ingest_stops_at: None,
        },
        context: Arc::new(context),
        budget_refusal: None,
        admission: Some(RequestAdmission::Admitted { max_events: 100 }),
        key_id: Uuid::from_u128(4),
        stale_until: None,
        not_after: None,
    }
}

struct CountingWriter {
    journal: FakeJournal,
    calls: AtomicUsize,
}
impl CountingWriter {
    fn new() -> Self {
        Self {
            journal: FakeJournal::new(FakeClocks::new(now(), TokioInstant::now())),
            calls: AtomicUsize::new(0),
        }
    }
}
impl JournalWriter for CountingWriter {
    async fn write(&self, input: WriteInput) -> Result<WriteOutput, WriteError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.journal.write(input).await
    }
}

#[tokio::test]
#[ignore = "registered under auth_ci (response-schemas); no external services required"]
async fn heavy_report_queue_does_not_slow_ingest_admission() {
    let queue = Arc::new(super::queue::ReportQueue::new());
    // Saturate org executing slots with slow "CH" holders (test-hook delay).
    let org = Uuid::new_v4();
    let mut holders = Vec::new();
    for _ in 0..super::queue::EXECUTING_PER_ORG {
        let q = queue.clone();
        holders.push(tokio::spawn(async move {
            let permit = q.admit(org, true).await.expect("heavy report slot");
            tokio::time::sleep(Duration::from_millis(400)).await;
            drop(permit);
        }));
    }
    // Let holders acquire before measuring ingest.
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        queue.heavy_raw_available_for_test() < super::queue::HEAVY_RAW_SERVICE,
        "report heavy-raw slots must be held during the measurement"
    );

    let writer = Arc::new(CountingWriter::new());
    let control = Arc::new(FakeControlPlane::new(now(), Lookup::Resolved(resolved())));
    let router = ingest_router(writer.clone(), control, ring()).expect("ingest router");

    let mut latencies = Vec::new();
    for i in 0..8 {
        let event_id = format!("019a0015-0000-7000-8000-{:012x}", i + 1);
        let body = json!({
            "schema_version": 1,
            "event_id": event_id,
            "name": "purchase",
            "occurred_at": now(),
        });
        let request = Request::builder()
            .method("POST")
            .uri(EVENTS_PATH)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {BACKEND}"))
            .body(Body::from(serde_json::to_vec(&body).expect("body")))
            .expect("request");
        let started = Instant::now();
        let response = router.clone().oneshot(request).await.expect("response");
        let elapsed = started.elapsed();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("body");
        let json: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(status, 202, "{json}");
        assert!(
            elapsed <= INGEST_LATENCY_BOUND,
            "ingest {elapsed:?} exceeded {INGEST_LATENCY_BOUND:?} while reports were saturated"
        );
        latencies.push(elapsed);
    }

    for h in holders {
        h.await.expect("holder");
    }
    assert!(writer.calls.load(Ordering::SeqCst) >= 8);
    let max = latencies.iter().max().copied().unwrap_or_default();
    assert!(
        max <= INGEST_LATENCY_BOUND,
        "max ingest latency {max:?} (bound from docs/operations: ≤ 200 ms)"
    );
}

/// Blocking — breakdown+until form is `raw` and captures a heavy-raw slot.
#[tokio::test]
#[ignore = "registered under auth_ci (response-schemas)"]
async fn breakdown_until_report_class_captures_heavy_cap() {
    use chrono::{NaiveDate, TimeZone};
    use chrono_tz::Tz;
    use metrilark_query::{CompareMode, Period, form_requires_past_raw, report_class};

    let tz: Tz = "Etc/UTC".parse().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap();
    let period = Period {
        from: NaiveDate::from_ymd_opt(2026, 11, 5).unwrap(),
        to: NaiveDate::from_ymd_opt(2026, 11, 11).unwrap(),
    };
    let past_raw = form_requires_past_raw(
        &[],
        true,
        CompareMode::PreviousPeriod,
        period,
        tz,
        now,
        true,
    );
    assert!(past_raw, "breakdown + until form must require past raw");
    let class = report_class(period, past_raw);
    assert_eq!(class.as_str(), "raw");

    let q = super::queue::ReportQueue::new();
    let before = q.heavy_raw_available_for_test();
    let _permit = q
        .admit(Uuid::new_v4(), class == metrilark_query::ReportClass::Raw)
        .await
        .expect("admit raw");
    assert_eq!(
        q.heavy_raw_available_for_test(),
        before - 1,
        "raw class must capture heavy-raw capacity"
    );
}
