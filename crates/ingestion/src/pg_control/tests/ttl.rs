//! Fresh for 60 s; a hit from 45 s of age refreshes in the background.
use super::fakes::{Reply, Rig, start};
use super::{advance, millis, public, secs, served, settle};
use chrono::Duration as Signed;
use tokio::time::Instant;

#[tokio::test(start_paused = true)]
async fn a_record_is_fresh_for_60_seconds_from_its_send() {
    let rig = Rig::new();
    let key = public(1);
    served(&rig, &key).await;
    rig.loader.set(Reply::Fail);
    advance(secs(44)).await;
    assert_eq!(served(&rig, &key).await.stale_until, None);
    assert_eq!(rig.loader.calls(), 1, "no read before 45 s");
    advance(millis(15_999)).await;
    let last_fresh = served(&rig, &key).await;
    assert_eq!(last_fresh.stale_until, None);
    assert_eq!(last_fresh.fetched_at_utc, start());
    advance(millis(1)).await;
    assert!(served(&rig, &key).await.stale_until.is_some());
}

#[tokio::test(start_paused = true)]
async fn one_background_refresh_for_many_hot_hits_and_nobody_waits() {
    let rig = Rig::new();
    let key = public(1);
    served(&rig, &key).await;
    advance(secs(44)).await;
    served(&rig, &key).await;
    assert_eq!(rig.loader.calls(), 1, "below 45 s a hit refreshes nothing");
    rig.loader.set(Reply::Slow(millis(300)));
    advance(secs(1)).await;
    let before = Instant::now();
    for _ in 0..20 {
        assert_eq!(served(&rig, &key).await.fetched_at_utc, start());
    }
    let (a, b, c) = tokio::join!(served(&rig, &key), served(&rig, &key), served(&rig, &key));
    for hit in [a, b, c] {
        assert_eq!(hit.fetched_at_utc, start());
    }
    assert!(Instant::now() - before < millis(300), "callers never wait");
    settle().await;
    assert_eq!(rig.loader.calls(), 2, "exactly one background refresh");
    advance(millis(300)).await;
    let replaced = served(&rig, &key).await;
    assert_eq!(replaced.fetched_at_utc, start() + Signed::seconds(45));
    assert_eq!(rig.loader.calls(), 2);
}

/// A refresh that failed is tried again once a second while the record is
/// still fresh, so one bad read at 45 s does not cost the key its last 15 s.
#[tokio::test(start_paused = true)]
async fn a_failed_refresh_of_a_hot_record_is_retried_once_a_second() {
    let rig = Rig::new();
    let key = public(1);
    served(&rig, &key).await;
    rig.loader.set(Reply::Fail);
    advance(secs(45)).await;
    for _ in 0..20 {
        assert_eq!(served(&rig, &key).await.stale_until, None, "still fresh");
        settle().await;
        advance(millis(250)).await;
    }
    assert_eq!(rig.loader.calls(), 1 + 5, "one refresh a second for 5 s");
    rig.loader.set(Reply::Record);
    advance(secs(1)).await;
    served(&rig, &key).await;
    settle().await;
    let replaced = served(&rig, &key).await;
    assert_eq!(replaced.fetched_at_utc, start() + Signed::seconds(51));
    assert_eq!(rig.loader.calls(), 1 + 6);
}
