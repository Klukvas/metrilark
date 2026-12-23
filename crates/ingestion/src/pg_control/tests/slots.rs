//! Load slots: requests past the limit wait their turn inside the load
//! deadline; one that gets no slot in time has failed its load.
use super::super::counter::{LOOKUP_TOTAL, READ_FAILURES_TOTAL, ReadSource};
use super::super::engine::{LOAD_DEADLINE, MIN_READ};
use super::fakes::{Reply, Rig};
use super::{
    advance, backend, is_expired, is_unavailable, millis, public, resolved, secs, served, settle,
};
use crate::http::tests::recorder::CounterLog;
use crate::http::{ControlPlane, Credential, Lookup};
use std::sync::Arc;
use tokio::time::Instant;

fn failures(log: &CounterLog, source: ReadSource) -> u64 {
    log.total(READ_FAILURES_TOTAL, &[("source", source.label())])
}

fn rig(sync: usize, background: usize) -> Arc<Rig> {
    Rig::limited(sync, background)
}

/// Every lookup at once, each in a task of its own.
async fn lookups(rig: &Arc<Rig>, keys: impl Iterator<Item = Credential>) -> Vec<Lookup> {
    let tasks: Vec<_> = keys
        .map(|key| {
            let rig = rig.clone();
            tokio::spawn(async move { rig.core.lookup(&key).await })
        })
        .collect();
    let mut answers = Vec::new();
    for task in tasks {
        answers.push(task.await.expect("task"));
    }
    answers
}

/// Takes one load slot with a read of `key` that hangs until its deadline.
/// A key of its own per call: the hung read leaves its key paused.
async fn hold_a_slot(rig: &Arc<Rig>, key: Credential) -> tokio::task::JoinHandle<Lookup> {
    rig.loader.set(Reply::Hang);
    let calls = rig.loader.calls();
    let holder = {
        let rig = rig.clone();
        tokio::spawn(async move { rig.core.lookup(&key).await })
    };
    settle().await;
    assert_eq!(rig.loader.calls(), calls + 1, "the holder is reading");
    holder
}

/// Before the fix a load past the limit did not run: with a healthy control
/// plane every cold request over the number of slots was refused (503).
#[tokio::test(start_paused = true)]
async fn more_cold_requests_than_slots_are_all_served_by_a_healthy_control_plane() {
    const REQUESTS: u32 = 40;
    let rig = rig(2, 0);
    rig.loader.set(Reply::Slow(millis(5)));
    let before = Instant::now();
    for answer in lookups(&rig, (0..REQUESTS).map(public)).await {
        resolved(answer);
    }
    assert_eq!(rig.loader.calls(), REQUESTS as usize, "one read per key");
    assert_eq!(rig.loader.peak(), 2, "never more reads than slots");
    assert_eq!(Instant::now() - before, millis(100), "two at a time");
}

/// `refresh` shares the slots and waits for its turn the same way.
#[tokio::test(start_paused = true)]
async fn refreshes_past_the_limit_wait_for_their_slot_too() {
    const REQUESTS: u32 = 10;
    let rig = rig(1, 0);
    rig.loader.set(Reply::Slow(millis(5)));
    let tasks: Vec<_> = (0..REQUESTS)
        .map(|n| {
            let rig = rig.clone();
            tokio::spawn(async move { rig.core.refresh(&backend(n)).await })
        })
        .collect();
    for task in tasks {
        resolved(task.await.expect("task"));
    }
    assert_eq!(rig.loader.calls(), REQUESTS as usize);
    assert_eq!(rig.loader.peak(), 1);
}

/// Loads of one key are not merged, but a request that waited for its slot
/// looks at the cache again: a burst on one cold key reads it once per slot.
#[tokio::test(start_paused = true)]
async fn a_burst_on_one_cold_key_reads_it_once_per_slot_at_most() {
    const REQUESTS: usize = 40;
    let log = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    let rig = rig(2, 0);
    rig.loader.set(Reply::Slow(millis(5)));
    for answer in lookups(&rig, (0..REQUESTS).map(|_| public(1))).await {
        resolved(answer);
    }
    assert_eq!(rig.loader.calls(), 2, "the two that found a slot free");
    let counted = |result| log.total(LOOKUP_TOTAL, &[("channel", "public"), ("result", result)]);
    assert_eq!(counted("loaded"), 2);
    assert_eq!(
        counted("hit"),
        REQUESTS as u64 - 2,
        "the rest from the cache"
    );
}

/// A request that waited behind a failed load of its own key does not
/// repeat it: that failure stands.
#[tokio::test(start_paused = true)]
async fn a_request_that_waited_behind_a_failed_load_of_its_key_does_not_read_again() {
    let rig = rig(1, 0);
    rig.loader.set(Reply::Hang);
    let key = backend(1);
    let first = {
        let rig = rig.clone();
        tokio::spawn(async move { rig.core.lookup(&backend(1)).await })
    };
    settle().await;
    // Late enough to get the slot with time left for a read of its own.
    advance(MIN_READ * 2).await;
    assert!(is_unavailable(&rig, &key).await);
    assert!(matches!(first.await.expect("task"), Lookup::Unavailable));
    assert_eq!(rig.loader.calls(), 1, "the hung read, and no second one");
}

/// No slot in time is a failed load, not a refusal on the spot: the request
/// waited, no read was sent, the failure is counted on its own and the key is
/// paused. A public record is served stale, a backend key known lately is
/// expired, a key never loaded is unavailable.
#[tokio::test(start_paused = true)]
async fn a_load_that_gets_no_slot_in_time_fails_without_a_read_and_pauses_the_key() {
    let log = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    let rig = rig(1, 0);
    let (stale, known, cold) = (public(1), backend(1), backend(2));
    served(&rig, &stale).await;
    served(&rig, &known).await;
    advance(secs(61)).await;
    let holder = hold_a_slot(&rig, public(900)).await;
    // The slot comes free at the holder's deadline: too late for these three.
    advance(millis(10)).await;
    let calls = rig.loader.calls();
    let before = Instant::now();
    let (first, second, third) = tokio::join!(
        rig.core.lookup(&stale),
        rig.core.lookup(&known),
        rig.core.lookup(&cold)
    );
    assert_eq!(Instant::now() - before, LOAD_DEADLINE - MIN_READ);
    assert!(resolved(first).stale_until.is_some(), "served stale");
    assert!(matches!(second, Lookup::Expired));
    assert!(matches!(third, Lookup::Unavailable));
    assert_eq!(rig.loader.calls(), calls, "no read was sent");
    assert_eq!(failures(&log, ReadSource::RecordQueue), 3);
    assert_eq!(failures(&log, ReadSource::Record), 0);
    // Paused: answered at once, and still without a read.
    let before = Instant::now();
    assert!(served(&rig, &stale).await.stale_until.is_some());
    assert!(is_expired(&rig, &known).await);
    assert!(is_unavailable(&rig, &cold).await);
    assert_eq!(Instant::now(), before);
    assert_eq!(rig.loader.calls(), calls);
    assert_eq!(failures(&log, ReadSource::RecordQueue), 3);
    advance(LOAD_DEADLINE).await;
    holder.await.expect("task");
}

/// `refresh` that gets no slot in time serves nothing, like its failed read,
/// and pauses nothing: the key is read at the next request.
#[tokio::test(start_paused = true)]
async fn a_refresh_that_gets_no_slot_in_time_serves_nothing_and_pauses_nothing() {
    let log = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    let rig = rig(1, 0);
    let (known, cold) = (backend(1), backend(2));
    served(&rig, &known).await;
    let holder = hold_a_slot(&rig, public(900)).await;
    advance(millis(10)).await;
    let calls = rig.loader.calls();
    let before = Instant::now();
    let (first, second) = tokio::join!(rig.core.refresh(&known), rig.core.refresh(&cold));
    assert_eq!(Instant::now() - before, LOAD_DEADLINE - MIN_READ);
    assert!(matches!(first, Lookup::Expired));
    assert!(matches!(second, Lookup::Unavailable));
    assert_eq!(rig.loader.calls(), calls, "no read was sent");
    assert_eq!(failures(&log, ReadSource::RecordQueue), 2);
    advance(LOAD_DEADLINE).await;
    holder.await.expect("task");
    rig.loader.set(Reply::Record);
    served(&rig, &cold).await;
    assert_eq!(rig.loader.calls(), calls + 1, "not paused");
}

/// A slot that comes free with less than `MIN_READ` left is not used for a
/// read that could not end in time.
#[tokio::test(start_paused = true)]
async fn a_slot_that_comes_too_late_for_a_read_is_not_used() {
    let rig = rig(1, 0);
    let holder = hold_a_slot(&rig, public(900)).await;
    // The slot comes free 1 ms after this request stopped waiting for it.
    advance(MIN_READ - millis(1)).await;
    let calls = rig.loader.calls();
    assert!(is_unavailable(&rig, &backend(1)).await);
    assert_eq!(rig.loader.calls(), calls);
    holder.await.expect("task");
    // One that still has `MIN_READ` left when the slot comes reads.
    let holder = hold_a_slot(&rig, public(901)).await;
    advance(MIN_READ + millis(1)).await;
    let calls = rig.loader.calls();
    assert!(is_unavailable(&rig, &backend(2)).await);
    assert_eq!(rig.loader.calls(), calls + 1, "the read was sent");
    holder.await.expect("task");
}

/// A pool of 1–2 gives no background slot: a hot key is read synchronously
/// once its 60 s are over, and a failed load pauses the key for one second
/// only, because nothing but a request can read it again.
#[tokio::test(start_paused = true)]
async fn without_background_slots_a_hot_key_is_read_again_at_60_seconds() {
    let rig = rig(1, 0);
    let key = backend(1);
    served(&rig, &key).await;
    advance(secs(46)).await;
    served(&rig, &key).await;
    settle().await;
    assert_eq!(rig.loader.calls(), 1, "no background task at 46 s");
    advance(secs(14)).await;
    served(&rig, &key).await;
    assert_eq!(rig.loader.calls(), 2, "read synchronously at 60 s");
    rig.loader.set(Reply::Fail);
    advance(secs(61)).await;
    assert!(is_expired(&rig, &key).await);
    assert_eq!(rig.loader.calls(), 3);
    advance(millis(999)).await;
    assert!(is_expired(&rig, &key).await, "paused after the failure");
    settle().await;
    assert_eq!(rig.loader.calls(), 3, "no background retry without a slot");
    rig.loader.set(Reply::Record);
    advance(millis(1)).await;
    served(&rig, &key).await;
    assert_eq!(rig.loader.calls(), 4, "read again after one second");
}
