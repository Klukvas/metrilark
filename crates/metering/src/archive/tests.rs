//! The archive against an in-memory evidence store: lock extension and the
//! `.done` of an object an earlier run already stored.

use super::{
    ArchiveDayOutcome, ArchiveStore, LedgerArchiveWriter, LockPolicy, StoreError, StoreFuture,
    done_day, done_key, extend_locks, object_key,
};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

type Objects = BTreeMap<String, (Vec<u8>, Option<DateTime<Utc>>)>;

#[derive(Default)]
struct Memory(Mutex<Objects>);

impl Memory {
    fn objects(&self) -> std::sync::MutexGuard<'_, Objects> {
        self.0.lock().expect("store")
    }
}

impl ArchiveStore for Memory {
    fn get<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<Vec<u8>>> {
        let found = self.objects().get(key).map(|(body, _)| body.clone());
        Box::pin(async move { Ok(found) })
    }
    fn put_new<'a>(
        &'a self,
        key: &'a str,
        body: Vec<u8>,
        retain_until: Option<DateTime<Utc>>,
    ) -> StoreFuture<'a, ()> {
        let mut objects = self.objects();
        let result = if objects.contains_key(key) {
            Err(StoreError::Precondition)
        } else {
            objects.insert(key.to_owned(), (body, retain_until));
            Ok(())
        };
        Box::pin(async move { result })
    }
    fn list(&self) -> StoreFuture<'_, Vec<String>> {
        let keys = self.objects().keys().cloned().collect();
        Box::pin(async move { Ok(keys) })
    }
    fn retain_until<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<DateTime<Utc>>> {
        let until = self.objects().get(key).and_then(|(_, until)| *until);
        Box::pin(async move { Ok(until) })
    }
    fn extend<'a>(&'a self, key: &'a str, until: DateTime<Utc>) -> StoreFuture<'a, ()> {
        if let Some(object) = self.objects().get_mut(key) {
            object.1 = Some(until);
        }
        Box::pin(async move { Ok(()) })
    }
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 16, 2, 0, 0)
        .single()
        .expect("now")
}

const COMPLIANCE: LockPolicy = LockPolicy::Compliance {
    lock_days: 400,
    extend_below_days: 60,
};

#[tokio::test]
async fn lock_extension_extends_short_locks_and_reports_the_shortest() {
    let store = Memory::default();
    for (key, days) in [
        ("ledger/a.json", Some(10)),
        ("ledger/b.json", Some(100)),
        ("ledger/c.json", None),
    ] {
        let until = days.map(|days| now() + Duration::days(days));
        store.objects().insert(key.to_owned(), (Vec::new(), until));
    }
    let report = extend_locks(&store, COMPLIANCE, now())
        .await
        .expect("extend");
    assert_eq!((report.objects, report.extended), (3, 2));
    assert_eq!(
        report.min_lock_seconds,
        Some(Duration::days(100).num_seconds())
    );
    assert_eq!(
        store.objects()["ledger/a.json"].1,
        Some(now() + Duration::days(400))
    );

    let substitute = LockPolicy::Substitute { lock_seconds: 7 };
    let report = extend_locks(&store, substitute, now())
        .await
        .expect("substitute");
    assert_eq!((report.extended, report.min_lock_seconds), (0, Some(7)));
}

#[tokio::test]
async fn done_of_a_stored_object_keeps_its_first_version() {
    let store = Arc::new(Memory::default());
    let day = NaiveDate::from_ymd_opt(2026, 12, 15).expect("day");
    let first = json!({"format": "metrilark.ledger_archive.v1", "day": "2026-12-15", "usage": [{}], "adjustments": []})
        .to_string()
        .into_bytes();
    store
        .objects()
        .insert(object_key(day), (first.clone(), None));
    // The stored object answers before any database read: the pool never connects.
    let pool = PgPoolOptions::new().connect_lazy_with(PgConnectOptions::new().port(1));
    let writer = LedgerArchiveWriter::new(pool, store.clone(), COMPLIANCE);

    let outcome = writer.archive_day(day, now()).await.expect("archive");
    assert_eq!(outcome, ArchiveDayOutcome::DoneForStoredObject);
    let (done, lock) = store.objects()[&done_key(day)].clone();
    let done: Value = serde_json::from_slice(&done).expect("done");
    let sha256: String = Sha256::digest(&first)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(done["sha256"], json!(sha256));
    assert_eq!(done["object"], json!("ledger/2026-12-15.json"));
    assert_eq!(lock, Some(now() + Duration::days(400)));

    // A repeat meets the taken `.done` and leaves it as it was.
    let again = writer
        .archive_day(day, now() + Duration::hours(1))
        .await
        .expect("repeat");
    assert_eq!(again, ArchiveDayOutcome::DoneForStoredObject);
    let repeat: Value = serde_json::from_slice(&store.objects()[&done_key(day)].0).expect("done");
    assert_eq!(repeat["done_at"], done["done_at"]);
}

#[test]
fn keys_round_trip_the_day() {
    let day = NaiveDate::from_ymd_opt(2026, 12, 15).expect("day");
    assert_eq!(object_key(day), "ledger/2026-12-15.json");
    assert_eq!(done_key(day), "ledger/2026-12-15.done.json");
    assert_eq!(done_day(&done_key(day)), Some(day));
    assert_eq!(done_day(&object_key(day)), None);
    assert_eq!(done_day("lifecycle/2026-12-15.done.json"), None);
}

fn scheduled_fixture() -> (Arc<Memory>, LedgerArchiveWriter) {
    let store = Arc::new(Memory::default());
    let pool = PgPoolOptions::new().connect_lazy_with(PgConnectOptions::new().port(1));
    let writer = LedgerArchiveWriter::new(pool, store.clone(), COMPLIANCE);
    (store, writer)
}

#[tokio::test]
async fn scheduled_interval_is_independent_of_written_days_and_visible_markers() {
    let (store, writer) = scheduled_fixture();
    let seal = now() - Duration::hours(3);
    let last = seal.date_naive();
    let first = last - Duration::days(13);
    assert!(
        writer
            .run_at_seal(now(), None)
            .await
            .expect("unsealed")
            .is_none()
    );
    for day in first.iter_days().take(14) {
        let object = json!({"format":super::ARCHIVE_FORMAT,"day":day,"usage":[],"adjustments":[]});
        store
            .objects()
            .insert(object_key(day), (object.to_string().into_bytes(), None));
    }
    for day in [first - Duration::days(30), last + Duration::days(1)] {
        store.objects().insert(done_key(day), (vec![0], None));
    }
    for count in [14, 0, 2] {
        if count == 2 {
            for edge in [first, last] {
                store.objects().remove(&done_key(edge));
            }
        }
        let run = writer
            .run_at_seal(now(), Some(seal))
            .await
            .expect("run")
            .expect("range");
        assert_eq!((run.from, run.through), (first, last));
        assert_eq!((run.as_of, run.sealed_until), (now(), seal));
        let written = run.written;
        assert_eq!(written.len(), count);
        if count > 0 {
            assert_eq!(written[0].0, first);
            assert_eq!(written[count - 1].0, last);
        }
    }
}

#[tokio::test]
async fn incomplete_archive_run_returns_no_candidate_interval() {
    let (store, writer) = scheduled_fixture();
    let last = now().date_naive() - Duration::days(1);
    let first = last - Duration::days(13);
    let body = json!({"format":super::ARCHIVE_FORMAT,"day":first,"usage":[],"adjustments":[]});
    store
        .objects()
        .insert(object_key(first), (body.to_string().into_bytes(), None));
    let second = first.succ_opt().expect("next");
    store
        .objects()
        .insert(object_key(second), (b"truncated".to_vec(), None));
    assert!(writer.run_at_seal(now(), Some(now())).await.is_err());
    assert!(store.objects().contains_key(&done_key(first)));
    assert!(!store.objects().contains_key(&done_key(second)));
    assert!(
        writer
            .run_at_seal(now(), Some(DateTime::<Utc>::MAX_UTC))
            .await
            .is_err()
    );
    assert!(
        writer
            .run_at_seal(DateTime::<Utc>::MIN_UTC, Some(now()))
            .await
            .is_err()
    );
}
