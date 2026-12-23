//! The lock run against an in-memory archive, with a local metrics recorder.
use super::*;
use chrono::Duration as Days;
use metrics::{
    Counter, Gauge, GaugeFn, Histogram, Key, KeyName, Metadata, Recorder, SharedString, Unit,
};
use metrilark_metering::archive::{StoreError, StoreFuture};
use std::collections::BTreeMap;
use std::sync::Mutex;

#[derive(Default)]
struct Locks(Mutex<BTreeMap<String, Option<DateTime<Utc>>>>);

impl ArchiveStore for Locks {
    fn get<'a>(&'a self, _key: &'a str) -> StoreFuture<'a, Option<Vec<u8>>> {
        Box::pin(async { Err(StoreError::Rejected) })
    }
    fn put_new<'a>(
        &'a self,
        _key: &'a str,
        _body: Vec<u8>,
        _retain_until: Option<DateTime<Utc>>,
    ) -> StoreFuture<'a, ()> {
        Box::pin(async { Err(StoreError::Rejected) })
    }
    fn list(&self) -> StoreFuture<'_, Vec<String>> {
        let keys = self.0.lock().expect("locks").keys().cloned().collect();
        Box::pin(async move { Ok(keys) })
    }
    fn retain_until<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<DateTime<Utc>>> {
        let until = self.0.lock().expect("locks").get(key).copied().flatten();
        Box::pin(async move { Ok(until) })
    }
    fn extend<'a>(&'a self, key: &'a str, until: DateTime<Utc>) -> StoreFuture<'a, ()> {
        self.0
            .lock()
            .expect("locks")
            .insert(key.to_owned(), Some(until));
        Box::pin(async { Ok(()) })
    }
}

/// Keeps the last value of every gauge this module sets, by name.
#[derive(Default)]
struct LastGauge(Arc<Mutex<BTreeMap<String, f64>>>);

impl LastGauge {
    fn value(&self, name: &str) -> Option<f64> {
        self.0.lock().expect("gauge").get(name).copied()
    }
}

struct Slot(Arc<Mutex<BTreeMap<String, f64>>>, String);

impl GaugeFn for Slot {
    fn increment(&self, _value: f64) {}
    fn decrement(&self, _value: f64) {}
    fn set(&self, value: f64) {
        self.0.lock().expect("gauge").insert(self.1.clone(), value);
    }
}

impl Recorder for LastGauge {
    fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn register_counter(&self, _: &Key, _: &Metadata<'_>) -> Counter {
        Counter::noop()
    }
    fn register_gauge(&self, key: &Key, _: &Metadata<'_>) -> Gauge {
        Gauge::from_arc(Arc::new(Slot(self.0.clone(), key.name().to_owned())))
    }
    fn register_histogram(&self, _: &Key, _: &Metadata<'_>) -> Histogram {
        Histogram::noop()
    }
}

#[tokio::test]
async fn ledger_archive_lock_extension_job_publishes_metric() {
    let now = Utc::now();
    let store = Locks::default();
    for (key, days) in [
        ("ledger/2026-12-01.json", 30),
        ("ledger/2026-12-01.done.json", 200),
    ] {
        store
            .0
            .lock()
            .expect("locks")
            .insert(key.to_owned(), Some(now + Days::days(days)));
    }
    let policy = LockPolicy::Compliance {
        lock_days: 400,
        extend_below_days: 60,
    };
    let report = extend_locks(&store, policy, now).await.expect("locks");
    assert_eq!(report.extended, 1);

    let recorder = LastGauge::default();
    metrics::with_local_recorder(&recorder, || publish(report, now));
    assert_eq!(
        recorder.value(MIN_LOCK_GAUGE),
        Some(Days::days(200).num_seconds() as f64)
    );
    assert_eq!(
        recorder.value(LOCK_SUCCESS_GAUGE),
        Some(now.timestamp() as f64)
    );

    // Garage: the substitute value, no object touched.
    let later = now + Days::hours(1);
    let substitute = extend_locks(&store, LockPolicy::Substitute { lock_seconds: 9 }, later)
        .await
        .expect("substitute");
    metrics::with_local_recorder(&recorder, || publish(substitute, later));
    assert_eq!(recorder.value(MIN_LOCK_GAUGE), Some(9.0));
    assert_eq!(
        recorder.value(LOCK_SUCCESS_GAUGE),
        Some(later.timestamp() as f64)
    );
}

#[tokio::test]
async fn empty_archive_run_is_a_success_without_a_lock_value() {
    let now = Utc::now();
    let policy = LockPolicy::Compliance {
        lock_days: 400,
        extend_below_days: 60,
    };
    let report = extend_locks(&Locks::default(), policy, now)
        .await
        .expect("empty archive");
    let recorder = LastGauge::default();
    metrics::with_local_recorder(&recorder, || publish(report, now));
    assert_eq!(recorder.value(MIN_LOCK_GAUGE), None);
    assert_eq!(
        recorder.value(LOCK_SUCCESS_GAUGE),
        Some(now.timestamp() as f64)
    );
}
