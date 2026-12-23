//! Step 9 against a substitute archive (in-memory evidence store) and a
//! control plane that keeps `ledger_archive_load`'s frontier rule.

use super::{
    ArchiveLoadError, ArchiveLoader, LoadedDay, VerifiedDay, days_newer_than, load_archive,
    read_pinned,
};
use crate::restore::cp_restore::ledger::{hex, sha256};
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metering::archive::{
    ARCHIVE_FORMAT, ArchiveStore, StoreError, StoreFuture, done_key, object_key,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Default)]
struct Store {
    originals: Mutex<BTreeMap<String, Vec<u8>>>,
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl Store {
    fn put(&self, key: String, body: Vec<u8>) {
        self.originals
            .lock()
            .expect("originals")
            .entry(key.clone())
            .or_insert_with(|| body.clone());
        self.objects.lock().expect("store").insert(key, body);
    }
}

impl ArchiveStore for Store {
    fn get<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<Vec<u8>>> {
        let body = self.objects.lock().expect("store").get(key).cloned();
        Box::pin(async move { Ok(body) })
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
        let keys = self
            .objects
            .lock()
            .expect("store")
            .keys()
            .cloned()
            .collect();
        Box::pin(async move { Ok(keys) })
    }

    fn retain_until<'a>(&'a self, _key: &'a str) -> StoreFuture<'a, Option<DateTime<Utc>>> {
        Box::pin(async { Ok(None) })
    }

    fn extend<'a>(&'a self, _key: &'a str, _until: DateTime<Utc>) -> StoreFuture<'a, ()> {
        Box::pin(async { Err(StoreError::Rejected) })
    }
}

/// The helper's rule: rows at or below `sealed_until` are skipped, newer
/// ones inserted and the frontier moved to the newest.
#[derive(Default)]
struct ControlPlane {
    sealed_until: Option<DateTime<Utc>>,
    rows: BTreeMap<(String, String), i64>,
}

impl ArchiveLoader for ControlPlane {
    async fn load(&mut self, day: &VerifiedDay) -> Result<LoadedDay, ArchiveLoadError> {
        let (mut inserted, mut skipped) = (0, 0);
        for row in day.usage.as_array().into_iter().flatten() {
            let hour: DateTime<Utc> = row["hour_utc"]
                .as_str()
                .expect("hour")
                .parse()
                .expect("hour");
            let key = (row["organization_id"].to_string(), hour.to_rfc3339());
            if self.sealed_until.is_some_and(|sealed| hour <= sealed)
                || self.rows.contains_key(&key)
            {
                skipped += 1;
                continue;
            }
            self.rows.insert(key, row["units"].as_i64().expect("units"));
            self.sealed_until = self.sealed_until.max(Some(hour));
            inserted += 1;
        }
        Ok(LoadedDay {
            day: day.day,
            inserted,
            skipped,
        })
    }
}

fn day(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").expect("day")
}

fn at(text: &str) -> DateTime<Utc> {
    text.parse().expect("time")
}

fn usage(organization: u128, hour: &str, units: i64) -> Value {
    json!({
        "organization_id": Uuid::from_u128(organization),
        "environment_id": Uuid::from_u128(organization + 100),
        "env_kind": "production",
        "source_class": "public_browser",
        "bill_class": "billable",
        "tariff_rules_version": 1,
        "hour_utc": hour,
        "units": units,
    })
}

/// The writer's object and `.done` for one day, as S9 writes them.
fn archive(store: &Store, text: &str, rows: &[Value]) -> Vec<u8> {
    let object = json!({
        "format": ARCHIVE_FORMAT,
        "day": text,
        "usage": rows,
        "adjustments": [],
    })
    .to_string()
    .into_bytes();
    let done = json!({
        "format": ARCHIVE_FORMAT,
        "day": text,
        "object": object_key(day(text)),
        "sha256": hex(&sha256(&object)),
        "bytes": object.len(),
        "usage_rows": rows.len(),
        "adjustment_rows": 0,
        "done_at": "2026-12-01T02:00:00Z",
    });
    store.put(object_key(day(text)), object.clone());
    store.put(done_key(day(text)), done.to_string().into_bytes());
    object
}

async fn read_archive(
    store: &Store,
    sealed: Option<DateTime<Utc>>,
    through: &str,
) -> Result<super::ArchivePlan, ArchiveLoadError> {
    read_pinned(
        store,
        sealed,
        day("2026-12-01"),
        day(through),
        |date| async move {
            store
                .originals
                .lock()
                .expect("originals")
                .get(&done_key(date))
                .cloned()
                .ok_or(StoreError::Rejected)
        },
    )
    .await
}

fn three_days() -> Store {
    let store = Store::default();
    archive(&store, "2026-12-01", &[usage(1, "2026-12-01T10:00:00Z", 5)]);
    archive(
        &store,
        "2026-12-02",
        &[
            usage(1, "2026-12-02T10:00:00Z", 7),
            usage(2, "2026-12-02T11:00:00Z", 3),
        ],
    );
    archive(&store, "2026-12-03", &[usage(2, "2026-12-03T00:00:00Z", 4)]);
    store
}

#[tokio::test]
async fn restore_step9_archive_load_vectors() {
    let store = three_days();
    // The restored ledger sealed up to 2026-12-01 23:00: only newer days load.
    let mut cp = ControlPlane {
        sealed_until: Some(at("2026-12-01T23:00:00Z")),
        ..ControlPlane::default()
    };
    let plan = read_archive(&store, cp.sealed_until, "2026-12-03")
        .await
        .expect("plan");
    let days: Vec<_> = plan.days.iter().map(|verified| verified.day).collect();
    assert_eq!(days, [day("2026-12-02"), day("2026-12-03")]);
    let totals = [(Uuid::from_u128(1), 7), (Uuid::from_u128(2), 7)];
    assert_eq!(plan.totals, BTreeMap::from(totals));
    let loaded = load_archive(&mut cp, &plan).await.expect("load");
    assert_eq!(loaded.iter().map(|day| day.inserted).sum::<i64>(), 3);
    assert_eq!(cp.sealed_until, Some(at("2026-12-03T00:00:00Z")));
    // A repeat: the loaded days hold nothing newer than the frontier.
    let again = read_archive(&store, cp.sealed_until, "2026-12-03")
        .await
        .expect("again");
    assert_eq!(
        again
            .days
            .iter()
            .map(|verified| verified.day)
            .collect::<Vec<_>>(),
        [day("2026-12-03")]
    );
    let repeated = load_archive(&mut cp, &again).await.expect("repeat");
    assert_eq!((repeated[0].inserted, repeated[0].skipped), (0, 1));
    // An older archive than the restored ledger loads nothing.
    let newer = Some(at("2026-12-03T23:00:00Z"));
    assert!(
        read_archive(&store, newer, "2026-12-03")
            .await
            .expect("older")
            .days
            .is_empty()
    );
}

#[tokio::test]
async fn a_changed_object_stops_the_step_before_any_write() {
    let store = three_days();
    // The day's object was replaced after its first `.done`.
    let replaced =
        json!({"format": ARCHIVE_FORMAT, "day": "2026-12-03", "usage": [], "adjustments": []});
    store.put(
        object_key(day("2026-12-03")),
        replaced.to_string().into_bytes(),
    );
    // Every day is verified before the first `ledger_archive_load`.
    let refused = read_archive(&store, None, "2026-12-03").await;
    assert_eq!(
        refused,
        Err(ArchiveLoadError::DigestMismatch(day("2026-12-03")))
    );
    // A `.done` without its object, or one naming another key.
    let store = three_days();
    store
        .objects
        .lock()
        .expect("store")
        .remove(&object_key(day("2026-12-02")));
    let missing = read_archive(&store, None, "2026-12-03").await;
    assert_eq!(
        missing,
        Err(ArchiveLoadError::ObjectMissing(day("2026-12-02")))
    );
    let store = three_days();
    let object = archive(&store, "2026-12-04", &[]);
    let foreign = json!({"format": ARCHIVE_FORMAT, "day": "2026-12-04", "object": "ledger/other.json",
        "sha256": hex(&sha256(&object)), "bytes": object.len(), "usage_rows": 0, "adjustment_rows": 0});
    store.put(
        done_key(day("2026-12-04")),
        foreign.to_string().into_bytes(),
    );
    let unreadable = read_archive(&store, None, "2026-12-04").await;
    assert_eq!(
        unreadable,
        Err(ArchiveLoadError::DoneUnreadable(day("2026-12-04")))
    );
}

#[test]
fn only_done_days_after_the_frontier_count() {
    let keys = [
        "ledger/2026-12-01.json",
        "ledger/2026-12-01.done.json",
        "ledger/2026-12-02.json",
        "ledger/2026-12-03.done.json",
        "ledger/notes.txt",
    ]
    .map(String::from);
    assert_eq!(
        days_newer_than(&keys, None),
        [day("2026-12-01"), day("2026-12-03")]
    );
    // A frontier inside the 1st still leaves its later hours to load.
    let inside = Some(at("2026-12-01T22:00:00Z"));
    assert_eq!(
        days_newer_than(&keys, inside),
        [day("2026-12-01"), day("2026-12-03")]
    );
    let last = Some(at("2026-12-01T23:00:00Z"));
    assert_eq!(days_newer_than(&keys, last), [day("2026-12-03")]);
}

#[tokio::test]
async fn negative_units_or_overflowing_totals_are_refused() {
    let store = Store::default();
    archive(
        &store,
        "2026-12-01",
        &[usage(1, "2026-12-01T10:00:00Z", -1)],
    );
    let negative = read_archive(&store, None, "2026-12-01").await;
    assert_eq!(
        negative,
        Err(ArchiveLoadError::ObjectUnreadable(day("2026-12-01")))
    );
    let store = Store::default();
    archive(
        &store,
        "2026-12-01",
        &[usage(1, "2026-12-01T10:00:00Z", i64::MAX)],
    );
    archive(&store, "2026-12-02", &[usage(1, "2026-12-02T10:00:00Z", 1)]);
    let overflow = read_archive(&store, None, "2026-12-02").await;
    assert_eq!(overflow, Err(ArchiveLoadError::TotalsOverflow));
}

#[tokio::test]
async fn missing_day_and_replaced_pair_are_refused_before_loading() {
    let store = three_days();
    store
        .objects
        .lock()
        .expect("objects")
        .remove(&done_key(day("2026-12-02")));
    assert_eq!(
        read_archive(&store, None, "2026-12-03").await,
        Err(ArchiveLoadError::InventoryMismatch)
    );
    let store = three_days();
    archive(
        &store,
        "2026-12-02",
        &[usage(1, "2026-12-02T10:00:00Z", 17)],
    );
    assert_eq!(
        read_archive(&store, None, "2026-12-03").await,
        Err(ArchiveLoadError::DigestMismatch(day("2026-12-02")))
    );
    assert_eq!(
        read_archive(&store, None, "2026-12-04").await,
        Err(ArchiveLoadError::InventoryMismatch)
    );
}

async fn preview(
    store: &Store,
    from: &str,
    through: &str,
) -> Result<super::ArchivePreview, ArchiveLoadError> {
    super::preview_pinned(store, day(from), day(through), |date| {
        std::future::ready(
            store
                .originals
                .lock()
                .expect("originals")
                .get(&done_key(date))
                .cloned()
                .ok_or(StoreError::Rejected),
        )
    })
    .await
}

#[tokio::test]
async fn preview_checks_exact_interval_and_returns_only_digests_and_totals() {
    let store = three_days();
    let summary = preview(&store, "2026-12-01", "2026-12-02")
        .await
        .expect("preview");
    assert_eq!(
        summary.units_by_organization,
        BTreeMap::from([(Uuid::from_u128(1), 12), (Uuid::from_u128(2), 3)])
    );
    assert_eq!(summary.sha256_by_day.len(), 2);
    let date = day("2026-12-01");
    assert_eq!(
        summary.sha256_by_day[&date],
        hex(&sha256(
            &store.objects.lock().expect("objects")[&object_key(date)]
        ))
    );
    let line = serde_json::to_value(summary).expect("json");
    assert_eq!(line.as_object().expect("object").len(), 4);
    assert!(!line.to_string().contains("environment_id"));
    assert_eq!(
        preview(&store, "2026-12-02", "2026-12-02")
            .await
            .expect("day")
            .units_by_organization[&Uuid::from_u128(1)],
        7
    );
    assert!(preview(&store, "2026-12-02", "2026-12-01").await.is_err());
    assert!(preview(&store, "2026-11-30", "2026-12-03").await.is_err());
    assert!(preview(&store, "2026-12-01", "2026-12-04").await.is_err());
    store
        .objects
        .lock()
        .expect("objects")
        .remove(&done_key(day("2026-12-02")));
    assert!(preview(&store, "2026-12-01", "2026-12-03").await.is_err());
}

#[tokio::test]
async fn preview_rejects_replaced_day_and_overflow_across_days() {
    let store = three_days();
    archive(
        &store,
        "2026-12-03",
        &[usage(1, "2026-12-03T10:00:00Z", 17)],
    );
    assert_eq!(
        preview(&store, "2026-12-01", "2026-12-03").await,
        Err(ArchiveLoadError::DigestMismatch(day("2026-12-03")))
    );
    let store = Store::default();
    archive(
        &store,
        "2026-12-01",
        &[usage(1, "2026-12-01T10:00:00Z", i64::MAX)],
    );
    archive(&store, "2026-12-02", &[usage(1, "2026-12-02T10:00:00Z", 1)]);
    assert_eq!(
        preview(&store, "2026-12-01", "2026-12-02").await,
        Err(ArchiveLoadError::TotalsOverflow)
    );
}

#[tokio::test]
async fn ambiguous_or_misplaced_usage_never_reaches_a_plan_or_load() {
    let date = "2026-12-01";
    let good = usage(1, "2026-12-01T10:00:00Z", 5);
    let mut other = good.clone();
    other["units"] = json!(6);
    for rows in [
        vec![good.clone(), good.clone()],
        vec![good.clone(), other],
        vec![usage(1, "2026-12-02T10:00:00Z", 5)],
        vec![usage(1, "2026-12-01T10:00:01Z", 5)],
        vec![usage(1, "2026-12-01T10:00:00Z", -1)],
        vec![usage(0, "2026-12-01T10:00:00Z", 1)],
        vec![json!({"organization_id":Uuid::from_u128(1),"units": 2})],
    ] {
        let store = Store::default();
        archive(&store, date, &rows);
        let refused = ArchiveLoadError::ObjectUnreadable(day(date));
        assert_eq!(preview(&store, date, date).await, Err(refused.clone()));
        assert_eq!(read_archive(&store, None, date).await, Err(refused));
    }
}

#[test]
fn matching_hash_cannot_excuse_duplicate_columns_or_missing_completion_time() {
    let date = day("2026-12-01");
    let store = three_days();
    let objects = store.objects.lock().expect("objects");
    let object = &objects[&object_key(date)];
    let done = std::str::from_utf8(&objects[&done_key(date)]).expect("text");
    let duplicate = done.replacen('{', r#"{"usage_rows":2,"#, 1);
    let mut missing: Value = serde_json::from_str(done).expect("record");
    missing.as_object_mut().expect("object").remove("done_at");
    for invalid in [duplicate, missing.to_string()] {
        assert_eq!(
            super::verify_day(date, invalid.as_bytes(), object),
            Err(ArchiveLoadError::DoneUnreadable(date))
        );
    }
    for body in [
        std::str::from_utf8(object)
            .expect("text")
            .replace(r#""units":5"#, r#""units":9,"units":5"#),
        std::str::from_utf8(object)
            .expect("text")
            .replacen('{', r#"{"usage":[],"#, 1),
    ] {
        let mut matched: Value = serde_json::from_str(done).expect("record");
        matched["sha256"] = json!(hex(&sha256(body.as_bytes())));
        matched["bytes"] = json!(body.len());
        assert_eq!(
            super::verify_day(date, matched.to_string().as_bytes(), body.as_bytes()),
            Err(ArchiveLoadError::ObjectUnreadable(date))
        );
    }
}
