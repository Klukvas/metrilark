//! From the condition to the header and the metric: 503 causes produced by the
//! HTTP layer and the control-plane snapshot, and the `reason` label of every
//! cause (ADR-0001 §11 «Метрика ответов приёма», ADR-0002 §10).
use super::{super::*, recorder::CounterLog, support::*};
use crate::{
    SourceClass,
    journal::{Persistence, WriteError, WriteOutput},
    retry::FixedJitter,
    validation::BODY_LIMIT,
};
use UnavailableReason::*;
use axum::body::Bytes;
use std::sync::atomic::Ordering;
use tower::ServiceExt;

/// Causes that only the budget snapshot of the control plane carries
/// (`Resolved::budget_refusal`); all of them are class 15 s ± 20 %.
const BUDGET_REFUSALS: [UnavailableReason; 9] = [
    JournalFull,
    OrganizationJournalShare,
    SideStagingPool,
    OrganizationSideShare,
    KeyBudget,
    VolumeLow,
    HorizonStalledAll,
    BudgetSnapshotStale,
    BudgetSnapshotMissing,
];
const CAPACITY: [(FixedJitter, &str); 3] = [
    (FixedJitter::Lowest, "12"),
    (FixedJitter::Center, "15"),
    (FixedJitter::Highest, "18"),
];
const TRANSIENT: [(FixedJitter, &str); 3] = [
    (FixedJitter::Lowest, "4"),
    (FixedJitter::Center, "5"),
    (FixedJitter::Highest, "6"),
];
const UNAVAILABLE_BODY: &str =
    r#"{"code":"temporarily_unavailable","message":"Temporarily unavailable. Retry later."}"#;

fn unavailable(reason: UnavailableReason) -> [(&'static str, &'static str); 2] {
    [("status", "503"), ("reason", reason.code())]
}

#[tokio::test]
async fn budget_refusals_of_the_snapshot_reach_the_header_and_the_metric() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    for reason in BUDGET_REFUSALS {
        for (jitter, expected) in CAPACITY {
            let scope = Resolved {
                budget_refusal: Some(reason),
                ..resolved(SourceClass::TrustedServer)
            };
            let h = Harness::with_jitter(scope, jitter);
            let (status, headers, body) = h.send(event()).await;
            assert_eq!(status, 503, "{reason:?}");
            assert_eq!(body["code"], "temporarily_unavailable", "{reason:?}");
            assert_eq!(headers["retry-after"], expected, "{reason:?} {jitter:?}");
            assert_eq!(h.writer.calls(), 0, "{reason:?}");
        }
        let total = recorder.total("ingest_responses_total", &unavailable(reason));
        assert_eq!(total, 3, "{reason:?}");
    }
}

#[tokio::test]
async fn an_exhausted_body_budget_is_503_body_budget_without_reading_the_body() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    for (jitter, expected) in TRANSIENT {
        let h = Harness::with_jitter(resolved(SourceClass::TrustedServer), jitter);
        // Default limit 256 > 128 held bodies: the body budget, not the
        // in-flight limit, is what refuses the next request.
        let mut held = Vec::new();
        for index in 0..INFLIGHT_BODY_BYTES / BODY_LIMIT {
            let mut scope = h.resolved.clone();
            scope.tenant.organization_id = uuid::Uuid::from_u128(1 + (index / 25) as u128);
            h.update(scope);
            let (body, polled) = super::limits::scripted(vec![], true);
            let app = h.router.clone();
            let req = request(SourceClass::TrustedServer, body);
            let task = tokio::spawn(async move { app.oneshot(req).await });
            while polled.load(Ordering::SeqCst) == 0 {
                if task.is_finished() {
                    panic!("held request exited before body polling: {:?}", task.await);
                }
                tokio::task::yield_now().await;
            }
            held.push(task);
        }
        let chunk = Ok(Bytes::from_static(b"private-marker"));
        let (body, polled) = super::limits::scripted(vec![chunk], false);
        let (status, headers, response) =
            call(&h.router, request(SourceClass::TrustedServer, body)).await;
        assert_eq!(status, 503);
        assert_eq!(response["code"], "temporarily_unavailable");
        assert_eq!(headers["retry-after"], expected, "{jitter:?}");
        assert_eq!(polled.load(Ordering::SeqCst), 0);
        assert_eq!(h.writer.calls(), 0);
        held.iter().for_each(tokio::task::JoinHandle::abort);
    }
    let total = recorder.total("ingest_responses_total", &unavailable(BodyBudget));
    assert_eq!(total, 3);
}

/// Fails every write with the scripted cause.
struct Failing(UnavailableReason);
impl JournalWriter for Failing {
    async fn write(&self, _: WriteInput) -> Result<WriteOutput, WriteError> {
        Err(WriteError::unavailable(self.0, Persistence::NotWritten))
    }
}

#[tokio::test]
async fn every_cause_reaches_the_metric_by_name_and_never_the_client() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    for reason in UnavailableReason::ALL {
        let control = Arc::new(fake::FakeControlPlane::new(
            now(),
            Lookup::Resolved(resolved(SourceClass::TrustedServer)),
        ));
        let app = ingest_router(Arc::new(Failing(reason)), control, ring()).expect("router");
        let req = request(SourceClass::TrustedServer, event().to_string());
        let (status, headers, body) = call_raw(&app, req).await;
        assert_eq!(status, 503, "{reason:?}");
        assert_eq!(
            std::str::from_utf8(&body),
            Ok(UNAVAILABLE_BODY),
            "{reason:?}"
        );
        let code = reason.code();
        for (name, value) in &headers {
            assert!(!name.contains(code), "{reason:?}: {name}");
            let value = String::from_utf8_lossy(value);
            assert!(!value.contains(code), "{reason:?}: {value}");
        }
        let total = recorder.total("ingest_responses_total", &unavailable(reason));
        assert_eq!(total, 1, "{reason:?}");
    }
    // The contract code of the body is never the label of a 503 any more.
    let generic = [("status", "503"), ("reason", "temporarily_unavailable")];
    assert_eq!(recorder.total("ingest_responses_total", &generic), 0);
}
