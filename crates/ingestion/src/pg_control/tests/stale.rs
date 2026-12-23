//! Stale-if-error: public records only, 360 s from the send, and never a
//! record the primary has since called unknown.
use super::super::engine::LOAD_DEADLINE;
use super::fakes::{Reply, Rig, start};
use super::{
    advance, backend, is_expired, is_unavailable, is_unknown, millis, public, secs, served, settle,
};
use chrono::Duration as Signed;
use tokio::time::Instant;

#[tokio::test(start_paused = true)]
async fn a_public_record_is_served_stale_until_360_seconds_from_its_send() {
    let rig = Rig::new();
    let key = public(1);
    served(&rig, &key).await;
    rig.loader.set(Reply::Fail);
    advance(secs(60)).await;
    let stale = served(&rig, &key).await;
    let until = start() + Signed::seconds(360);
    assert_eq!(stale.stale_until, Some(until));
    assert_eq!(stale.context.coverage.until, until);
    assert_eq!(stale.fetched_at_utc, start());
    for _ in 60..359 {
        advance(secs(1)).await;
        assert_eq!(served(&rig, &key).await.stale_until, Some(until));
    }
    advance(secs(1)).await;
    assert!(is_expired(&rig, &key).await, "360 s from the send");
}

#[tokio::test(start_paused = true)]
async fn a_backend_record_is_never_served_past_60_seconds() {
    let rig = Rig::new();
    let key = backend(1);
    served(&rig, &key).await;
    rig.loader.set(Reply::Fail);
    advance(secs(60)).await;
    assert!(is_expired(&rig, &key).await);
    advance(secs(10)).await;
    assert!(is_expired(&rig, &key).await);
}

#[tokio::test(start_paused = true)]
async fn a_hanging_primary_still_yields_the_stale_record_within_the_deadline() {
    let rig = Rig::new();
    let key = public(1);
    served(&rig, &key).await;
    rig.loader.set(Reply::Hang);
    advance(secs(60)).await;
    let before = Instant::now();
    let stale = served(&rig, &key).await;
    assert!(stale.stale_until.is_some());
    let waited = Instant::now() - before;
    assert!(
        waited <= LOAD_DEADLINE && waited < millis(500),
        "{waited:?}"
    );
}

/// No request waits for a paused key. Background retries go on once a
/// second, each failed one starts the pause again, and the first one that
/// succeeds ends it.
#[tokio::test(start_paused = true)]
async fn a_paused_key_is_answered_at_once_and_retried_in_the_background_once_a_second() {
    let rig = Rig::new();
    let key = public(1);
    served(&rig, &key).await;
    rig.loader.set(Reply::Fail);
    advance(secs(60)).await;
    served(&rig, &key).await;
    assert_eq!(rig.loader.calls(), 2, "the failed synchronous read");
    let at_once = || async {
        let before = Instant::now();
        let record = served(&rig, &key).await;
        assert_eq!(Instant::now(), before, "nobody waits for a paused key");
        settle().await;
        record
    };
    // 7 s of requests, well past the 3 s of the first pause.
    for _ in 0..28 {
        advance(millis(250)).await;
        assert!(at_once().await.stale_until.is_some());
    }
    assert_eq!(rig.loader.calls(), 2 + 7, "one background retry a second");
    rig.loader.set(Reply::Record);
    advance(secs(1)).await;
    assert!(at_once().await.stale_until.is_some(), "started the retry");
    assert_eq!(
        at_once().await.stale_until,
        None,
        "the retry ended the pause"
    );
    assert_eq!(rig.loader.calls(), 2 + 8);
}

#[tokio::test(start_paused = true)]
async fn unknown_drops_the_record_and_a_later_failure_cannot_revive_it() {
    let rig = Rig::new();
    let key = public(1);
    served(&rig, &key).await;
    advance(secs(60)).await;
    rig.loader.set(Reply::Unknown);
    assert!(is_unknown(&rig, &key).await);
    rig.loader.set(Reply::Fail);
    advance(secs(1)).await;
    assert!(is_unknown(&rig, &key).await, "negative entry");
    assert_eq!(rig.loader.calls(), 2);
    advance(secs(60)).await;
    assert!(is_unavailable(&rig, &key).await, "no stale revocation");
    assert_eq!(rig.loader.calls(), 3);
}
