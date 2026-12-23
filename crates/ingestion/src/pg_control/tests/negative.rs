//! Negative cache, `refresh` past both caches and the closed metric labels.
use super::super::counter::{Outcome, channel_label};
use super::fakes::{Reply, Rig};
use super::{advance, backend, is_unavailable, is_unknown, public, resolved, secs, served};
use crate::http::{ControlPlane, KeyChannel, Lookup};
use std::collections::HashSet;

#[tokio::test(start_paused = true)]
async fn unknown_is_kept_for_60_seconds_on_both_channels() {
    for key in [public(1), backend(1)] {
        let rig = Rig::new();
        rig.loader.set(Reply::Unknown);
        assert!(is_unknown(&rig, &key).await);
        for _ in 0..59 {
            advance(secs(1)).await;
            assert!(is_unknown(&rig, &key).await);
        }
        assert_eq!(rig.loader.calls(), 1, "one read for a minute of misses");
        advance(secs(1)).await;
        assert!(is_unknown(&rig, &key).await);
        assert_eq!(rig.loader.calls(), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn a_failure_is_never_cached_as_unknown() {
    let rig = Rig::new();
    let key = public(1);
    rig.loader.set(Reply::Fail);
    assert!(is_unavailable(&rig, &key).await);
    rig.loader.set(Reply::Record);
    advance(secs(5)).await;
    served(&rig, &key).await;
    assert_eq!(rig.loader.calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn refresh_reads_past_both_caches_and_updates_them() {
    let rig = Rig::new();
    let key = public(1);
    rig.loader.set(Reply::Unknown);
    assert!(is_unknown(&rig, &key).await);
    rig.loader.set(Reply::Record);
    resolved(rig.core.refresh(&key).await);
    served(&rig, &key).await;
    assert_eq!(rig.loader.calls(), 2, "refresh replaced the negative entry");
    rig.loader.set(Reply::Unknown);
    assert!(matches!(rig.core.refresh(&key).await, Lookup::Unknown));
    rig.loader.set(Reply::Record);
    assert!(is_unknown(&rig, &key).await, "and dropped the positive one");
    assert_eq!(rig.loader.calls(), 3);
    resolved(rig.core.refresh(&key).await);
    rig.loader.set(Reply::Fail);
    // A key just loaded is known: its failed read is an expiry, not a miss.
    assert!(matches!(rig.core.refresh(&key).await, Lookup::Expired));
    assert_eq!(
        served(&rig, &key).await.stale_until,
        None,
        "cache untouched"
    );
    assert_eq!(rig.loader.calls(), 5);
}

#[tokio::test(start_paused = true)]
async fn refresh_never_serves_stale() {
    let rig = Rig::new();
    let key = public(1);
    served(&rig, &key).await;
    rig.loader.set(Reply::Fail);
    advance(secs(60)).await;
    assert!(matches!(rig.core.refresh(&key).await, Lookup::Expired));
}

#[test]
fn metric_labels_are_a_closed_set_without_identifiers() {
    let results: HashSet<_> = Outcome::ALL.iter().map(|outcome| outcome.label()).collect();
    assert_eq!(
        results,
        HashSet::from([
            "hit",
            "stale",
            "loaded",
            "unknown",
            "negative_hit",
            "expired",
            "unavailable",
            "limited"
        ])
    );
    assert_eq!(channel_label(KeyChannel::Public), "public");
    assert_eq!(channel_label(KeyChannel::Backend), "backend");
}
