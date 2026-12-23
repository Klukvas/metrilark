//! Per-event counters of ADR-0002 §13 and the «подозрение на повтор вне окна»
//! predicate of §12 (UUIDv7 time older than `accepted_at − W`, W = 96 h, §7).
use super::{super::response::replay_suspected, labels::MetricLog, support::*};
use crate::SourceClass;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// A hyphenated RFC 9562 UUIDv7 minted at `at`, unique by `tail`.
fn uuid7(at: DateTime<Utc>, tail: u64) -> String {
    let millis = format!("{:012x}", at.timestamp_millis());
    format!("{}-{}-7000-8000-{tail:012x}", &millis[..8], &millis[8..])
}
fn window() -> Duration {
    Duration::hours(96)
}

#[test]
fn replay_is_suspected_only_strictly_beyond_the_window() {
    let accepted = now();
    assert!(!replay_suspected(&uuid7(accepted - window(), 1), accepted));
    let older = accepted - window() - Duration::milliseconds(1);
    assert!(replay_suspected(&uuid7(older, 1), accepted));
    assert!(!replay_suspected(&uuid7(accepted, 1), accepted));
}

#[test]
fn ids_from_the_future_or_not_uuidv7_are_never_suspected() {
    let accepted = now();
    let old = uuid7(accepted - Duration::days(30), 1);
    assert!(replay_suspected(&old, accepted));
    assert!(!replay_suspected(
        &uuid7(accepted + Duration::days(1), 1),
        accepted
    ));
    let not_v7 = [
        // Version 4 with the same time bits.
        old.replacen("-7000-", "-4000-", 1),
        // Version 7 with a non-RFC 9562 variant (Microsoft, 110x).
        old.replacen("-8000-", "-c000-", 1),
        // Simple, braced and URN forms of the same id: not the 36-char form.
        old.replace('-', ""),
        format!("{{{old}}}"),
        format!("urn:uuid:{old}"),
        "not-a-uuid-at-all-0000".to_owned(),
        String::new(),
    ];
    for id in not_v7 {
        assert!(!replay_suspected(&id, accepted), "{id}");
    }
}

fn at(event_id: &str, occurred_at: DateTime<Utc>) -> Value {
    let mut payload = event();
    payload["event_id"] = json!(event_id);
    payload["occurred_at"] = json!(occurred_at);
    payload
}
fn labels(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut labels: Vec<_> = pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    labels.sort();
    labels
}
fn expected(rows: &[(&str, &str, &str, u64)]) -> BTreeMap<Vec<(String, String)>, u64> {
    rows.iter()
        .map(|(key, value, source, count)| {
            (labels(&[(key, value), ("source_class", source)]), *count)
        })
        .collect()
}

/// Browser batch: late, clock skew, both time rejections and an accepted
/// UUIDv7 minted beyond the window (plus one exactly at its edge).
async fn browser_batch() {
    let h = Harness::new(SourceClass::PublicBrowser);
    let fresh = |tail| uuid7(now(), tail);
    let edge = uuid7(now() - window(), 6);
    let beyond = uuid7(now() - window() - Duration::milliseconds(1), 5);
    let batch = json!({"events": [
        at(&fresh(1), now() - Duration::minutes(11)),
        at(&fresh(2), now() + Duration::minutes(11)),
        at(&fresh(3), now() + Duration::hours(25)),
        at(&fresh(4), now() - Duration::hours(25)),
        at(&beyond, now()),
        at(&edge, now()),
    ]});
    let (status, _, body) = h.send(batch).await;
    assert_eq!(status, 202);
    let statuses: Vec<_> = (0..6)
        .map(|i| body["results"][i]["status"].clone())
        .collect();
    let accepted = "accepted";
    let rejected = "rejected";
    assert_eq!(
        statuses,
        [accepted, accepted, rejected, rejected, accepted, accepted]
    );
}
/// Trusted batch after one accepted event: a `business_key` duplicate and a
/// late event.
async fn trusted_batch() {
    let h = Harness::new(SourceClass::TrustedServer);
    let mut first = at(&uuid7(now(), 11), now());
    first["business_key"] = json!("order-1");
    assert_eq!(h.send(first.clone()).await.0, 202);
    let mut again = first;
    again["event_id"] = json!(uuid7(now(), 12));
    let late = at(&uuid7(now(), 13), now() - Duration::hours(2));
    let (status, _, body) = h.send(json!({"events": [again, late]})).await;
    assert_eq!(status, 202);
    assert_eq!(body["results"][0]["code"], "business_key_duplicate");
}

#[tokio::test]
async fn a_batch_gives_exactly_the_expected_flag_and_rejection_increments() {
    let log = MetricLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    browser_batch().await;
    trusted_batch().await;
    let browser = "public_browser";
    let trusted = "trusted_server";
    assert_eq!(
        log.counts("ingest_event_flags_total"),
        expected(&[
            ("flag", "late", browser, 1),
            ("flag", "clock_skew", browser, 1),
            ("flag", "replay_suspected", browser, 1),
            ("flag", "business_key_duplicate", trusted, 1),
            ("flag", "late", trusted, 1),
        ])
    );
    assert_eq!(
        log.counts("ingest_event_rejections_total"),
        expected(&[
            ("code", "invalid_occurred_at", browser, 1),
            ("code", "event_too_old", browser, 1),
        ])
    );
    let result = |value: &str| labels(&[("result", value)]);
    assert_eq!(
        log.counts("ingest_events_total"),
        BTreeMap::from([
            (result("accepted"), 6),
            (result("rejected"), 2),
            (result("duplicate"), 1),
        ])
    );
}

#[tokio::test]
async fn a_single_rejected_event_is_counted_by_its_code() {
    let log = MetricLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    let h = Harness::new(SourceClass::TrustedServer);
    let too_old = at(&uuid7(now(), 21), now() - Duration::hours(73));
    let (status, _, body) = h.send(too_old).await;
    assert_eq!((status, &body["code"]), (400, &json!("event_too_old")));
    assert_eq!(
        log.counts("ingest_event_rejections_total"),
        expected(&[("code", "event_too_old", "trusted_server", 1)])
    );
    let reason = labels(&[("status", "400"), ("reason", "event_too_old")]);
    assert_eq!(
        log.counts("ingest_responses_total"),
        BTreeMap::from([(reason, 1)])
    );
}

#[tokio::test(start_paused = true)]
async fn input_eps_counts_split_events_once_including_every_admission_refusal() {
    let log = MetricLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    let h = Harness::new(SourceClass::TrustedServer);
    let batch = json!({"events":vec![json!({});100]});
    for _ in 0..3 {
        assert_eq!(h.send(batch.clone()).await.0, 202);
    }
    assert_eq!(h.send(batch.clone()).await.0, 503);
    h.control
        .set_admission_snapshot(Ok(Some(crate::admission::tests::snapshot(2, 1000, None))));
    assert_eq!(h.send(batch.clone()).await.0, 429);
    h.control
        .set_admission_snapshot(Ok(Some(crate::admission::tests::snapshot(2, 0, None))));
    let mut inactive = h.resolved.clone();
    inactive.plan.state = crate::http::EntitlementState::Inactive;
    h.update(inactive);
    assert_eq!(h.send(batch.clone()).await.0, 429);
    h.control
        .set_admission_snapshot(Err(crate::journal::UnavailableReason::BudgetSnapshotStale));
    assert_eq!(h.send(batch).await.0, 503);
    assert_eq!(
        log.counts("ingest_input_events_total"),
        BTreeMap::from([(vec![], 700)])
    );
    assert_eq!(log.counts("ingest_events_total").values().sum::<u64>(), 300);
}
