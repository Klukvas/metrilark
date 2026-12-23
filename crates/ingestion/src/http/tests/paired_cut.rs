//! Publication between the verdict and a later read must not mix two cuts.
use super::{super::*, support::*};
use crate::SourceClass;
use crate::admission::{Snapshot, tests::snapshot};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

struct PublishingControl {
    current: Mutex<Snapshot>,
    next: Snapshot,
    reads: AtomicUsize,
    record: Resolved,
}
impl ControlPlane for PublishingControl {
    async fn lookup(&self, _: &Credential) -> Lookup {
        let mut record = self.record.clone();
        record.admission = Some(RequestAdmission::Refused {
            code: RefusalCode::RateLimited,
            retry_after: 60,
        });
        record.context = Arc::new(IngestContext {
            step6: Some(crate::journal::Step6Witness::Refused {
                code: RefusalCode::RateLimited,
                retry_after: 60,
            }),
            ..record.context.as_ref().clone()
        });
        Lookup::Resolved(record)
    }
    fn recheck_admission(&self, mut resolved: Resolved) -> (Resolved, Snapshot) {
        let captured = self.current.lock().unwrap().clone();
        resolved.admission = self.record.admission;
        resolved.context = Arc::new(IngestContext {
            step6: self.record.context.step6.clone(),
            ..resolved.context.as_ref().clone()
        });
        // Force another publication before HTTP receives the paired answer.
        *self.current.lock().unwrap() = self.next.clone();
        (resolved, captured)
    }
    fn admission_snapshot(&self) -> Snapshot {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.current.lock().unwrap().clone()
    }
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        now()
    }
}
#[tokio::test]
async fn http_uses_the_returned_pair_even_when_another_cut_is_published_before_return() {
    let writer = Arc::new(Writer::new());
    let control = Arc::new(PublishingControl {
        current: Mutex::new(Ok(Some(snapshot(2, 0, None)))),
        next: Ok(Some(snapshot(2, 1000, None))),
        reads: AtomicUsize::new(0),
        record: resolved(SourceClass::TrustedServer),
    });
    let router = ingest_router(writer.clone(), control.clone(), ring()).unwrap();
    let (status, _, body) = call(
        &router,
        request(SourceClass::TrustedServer, event().to_string()),
    )
    .await;
    assert_eq!(status, 202, "{body}");
    assert_eq!(writer.calls(), 1);
    assert_eq!(
        control.reads.load(Ordering::SeqCst),
        1,
        "one read for the lookup before the body, none after"
    );
}

struct RacingControl {
    current: Mutex<Snapshot>,
    published: Snapshot,
    listener: Mutex<std::sync::Weak<crate::admission::RateLimits>>,
    rechecks: AtomicUsize,
    record: Resolved,
}
impl ControlPlane for RacingControl {
    async fn lookup(&self, _: &Credential) -> Lookup {
        Lookup::Resolved(self.record.clone())
    }
    fn recheck_admission(&self, mut resolved: Resolved) -> (Resolved, Snapshot) {
        let captured = self.current.lock().unwrap().clone();
        if self.rechecks.fetch_add(1, Ordering::SeqCst) == 0 {
            *self.current.lock().unwrap() = self.published.clone();
            let rates = self.listener.lock().unwrap().upgrade().unwrap();
            match &self.published {
                Ok(Some(snapshot)) => rates.observe_snapshot(snapshot),
                _ => rates.invalidate_snapshot(crate::admission::next_revision()),
            }
        } else {
            resolved.budget_refusal = Some(UnavailableReason::JournalFull);
        }
        (resolved, captured)
    }
    fn attach_rate_limits(&self, rates: std::sync::Weak<crate::admission::RateLimits>) {
        *self.listener.lock().unwrap() = rates;
    }
    fn admission_snapshot(&self) -> Snapshot {
        self.current.lock().unwrap().clone()
    }
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        now()
    }
}
#[tokio::test]
async fn publication_or_invalidation_between_budget_check_and_debit_rechecks_budget() {
    for invalidated in [false, true] {
        let old = snapshot(2, 0, None);
        let published = if invalidated {
            Err(UnavailableReason::BudgetSnapshotMissing)
        } else {
            Ok(Some(snapshot(1, 0, None)))
        };
        let writer = Arc::new(Writer::new());
        let control = Arc::new(RacingControl {
            current: Mutex::new(Ok(Some(old))),
            published,
            listener: Mutex::new(std::sync::Weak::new()),
            rechecks: AtomicUsize::new(0),
            record: resolved(SourceClass::TrustedServer),
        });
        let router = ingest_router(writer.clone(), control.clone(), ring()).unwrap();
        let (status, _, body) = call(
            &router,
            request(SourceClass::TrustedServer, event().to_string()),
        )
        .await;
        assert_eq!(status, 503, "{body}");
        assert_eq!(writer.calls(), 0);
        assert_eq!(control.rechecks.load(Ordering::SeqCst), 2);
    }
}

struct MissingPairControl {
    record: Resolved,
    rechecks: AtomicUsize,
}
impl ControlPlane for MissingPairControl {
    async fn lookup(&self, _: &Credential) -> Lookup {
        Lookup::Resolved(self.record.clone())
    }
    fn attach_rate_limits(&self, rates: std::sync::Weak<crate::admission::RateLimits>) {
        rates
            .upgrade()
            .unwrap()
            .observe_snapshot(&snapshot(2, 0, None));
    }
    fn recheck_admission(&self, resolved: Resolved) -> (Resolved, Snapshot) {
        self.rechecks.fetch_add(1, Ordering::SeqCst);
        (resolved, Ok(None))
    }
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        now()
    }
}
#[tokio::test]
async fn non_updating_adapter_fails_closed_after_bounded_revision_retries() {
    let writer = Arc::new(Writer::new());
    let control = Arc::new(MissingPairControl {
        record: resolved(SourceClass::TrustedServer),
        rechecks: AtomicUsize::new(0),
    });
    let router = ingest_router(writer.clone(), control.clone(), ring()).unwrap();
    assert_eq!(
        call(
            &router,
            request(SourceClass::TrustedServer, event().to_string())
        )
        .await
        .0,
        503
    );
    assert_eq!(writer.calls(), 0);
    assert_eq!(control.rechecks.load(Ordering::SeqCst), 3);
}
