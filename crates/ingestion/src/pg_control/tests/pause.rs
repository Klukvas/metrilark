//! The pause of a key after a failed load: who reads the key again, and
//! when.
use super::super::cache::{FAILURE_BACKOFF, PAUSE_MEMORY, RETRY_INTERVAL};
use super::super::counter::{READ_FAILURES_TOTAL, ReadSource};
use super::super::engine::LOAD_DEADLINE;
use super::fakes::{Reply, Rig};
use super::{advance, backend, is_unavailable, millis, public, resolved, secs, served, settle};
use crate::http::tests::recorder::CounterLog;
use crate::http::{ControlPlane, Credential, Lookup};
use crate::retry::RetryClass;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio::time::Instant;

fn lookup(rig: &Arc<Rig>, key: Credential) -> JoinHandle<Lookup> {
    let rig = rig.clone();
    tokio::spawn(async move { rig.core.lookup(&key).await })
}

/// A public record served stale after a failed read, with the pause of its
/// key over: the next request is the one that reads it again.
async fn after_the_pause(key: &Credential) -> Arc<Rig> {
    let rig = Rig::limited(4, 0);
    served(&rig, key).await;
    rig.loader.set(Reply::Fail);
    advance(secs(60)).await;
    assert!(served(&rig, key).await.stale_until.is_some());
    advance(RETRY_INTERVAL).await;
    rig
}

/// A client told to come back in 5 s ± 20 % must not come back into the
/// pause: its retry would be refused without a read of its own. And a pause
/// forgotten before its end would end early.
#[test]
fn the_pause_ends_before_the_earliest_retry_a_client_is_told() {
    let (earliest, _) = RetryClass::Transient.bounds();
    assert!(FAILURE_BACKOFF < Duration::from_secs(u64::from(earliest)));
    assert!(RETRY_INTERVAL < FAILURE_BACKOFF);
    assert!(PAUSE_MEMORY > FAILURE_BACKOFF);
}

/// Before the fix every request of a key went back to the queue when its
/// pause ran out: with the control plane down each of them waited for a slot
/// or a read. Now one does, and the others are answered as in the pause.
#[tokio::test(start_paused = true)]
async fn after_the_pause_one_request_reads_the_key_and_the_rest_do_not_wait() {
    let key = public(1);
    let rig = after_the_pause(&key).await;
    rig.loader.set(Reply::Hang);
    let calls = rig.loader.calls();
    let probe = lookup(&rig, public(1));
    settle().await;
    assert_eq!(rig.loader.calls(), calls + 1, "the one that reads");
    let before = Instant::now();
    for _ in 0..20 {
        assert!(served(&rig, &key).await.stale_until.is_some());
    }
    assert_eq!(Instant::now(), before, "nobody else waits");
    assert_eq!(rig.loader.calls(), calls + 1, "and nobody else reads");
    // Its read ends at the deadline and the key is paused again.
    assert!(resolved(probe.await.expect("task")).stale_until.is_some());
    assert_eq!(Instant::now() - before, LOAD_DEADLINE);
    let before = Instant::now();
    assert!(served(&rig, &key).await.stale_until.is_some());
    assert_eq!((Instant::now(), rig.loader.calls()), (before, calls + 1));
    // The next one after that pause finds the control plane back.
    rig.loader.set(Reply::Record);
    advance(RETRY_INTERVAL).await;
    assert_eq!(served(&rig, &key).await.stale_until, None);
    assert_eq!(rig.loader.calls(), calls + 2);
}

/// The request that reads the key again may be dropped by its client: the
/// next one takes its place instead of being answered from the pause for good.
#[tokio::test(start_paused = true)]
async fn a_dropped_reader_after_the_pause_gives_way_to_the_next_request() {
    let key = public(1);
    let rig = after_the_pause(&key).await;
    rig.loader.set(Reply::Hang);
    let calls = rig.loader.calls();
    let probe = lookup(&rig, public(1));
    settle().await;
    probe.abort();
    assert!(probe.await.expect_err("aborted").is_cancelled());
    rig.loader.set(Reply::Record);
    assert_eq!(served(&rig, &key).await.stale_until, None, "read again");
    assert_eq!(rig.loader.calls(), calls + 2);
}

/// A key paused because its request got no slot in time is loaded by a
/// background retry as soon as a request asks for it again.
#[tokio::test(start_paused = true)]
async fn a_key_paused_for_want_of_a_slot_comes_back_through_a_background_retry() {
    let rig = Rig::limited(1, 1);
    let key = backend(1);
    rig.loader.set(Reply::Hang);
    let holder = lookup(&rig, public(900));
    settle().await;
    advance(millis(10)).await;
    assert!(is_unavailable(&rig, &key).await, "no slot in time");
    let calls = rig.loader.calls();
    rig.loader.set(Reply::Record);
    let before = Instant::now();
    assert!(is_unavailable(&rig, &key).await, "paused: answered at once");
    settle().await;
    assert_eq!(rig.loader.calls(), calls + 1, "the background retry");
    assert_eq!(served(&rig, &key).await.stale_until, None);
    assert_eq!(rig.loader.calls(), calls + 1, "served from the cache");
    assert_eq!(Instant::now(), before, "and nobody waited");
    advance(LOAD_DEADLINE).await;
    holder.await.expect("task");
}

/// Before the fix a retry that found the background slots busy was spent all
/// the same: the key waited a second for its next try, and with one slot and
/// several paused keys it could sit out its whole pause without a read.
#[tokio::test(start_paused = true)]
async fn a_retry_that_found_no_background_slot_is_not_spent() {
    let rig = Rig::limited(2, 1);
    let (first, second) = (backend(1), backend(2));
    rig.loader.set(Reply::Fail);
    assert!(is_unavailable(&rig, &first).await);
    assert!(is_unavailable(&rig, &second).await);
    rig.loader.set(Reply::Hang);
    assert!(is_unavailable(&rig, &first).await);
    settle().await;
    let calls = rig.loader.calls();
    assert_eq!(calls, 3, "the retry of the first key holds the only slot");
    assert!(is_unavailable(&rig, &second).await);
    settle().await;
    assert_eq!(rig.loader.calls(), calls, "no slot: no retry of the second");
    advance(LOAD_DEADLINE).await;
    rig.loader.set(Reply::Record);
    // 0.4 s into its pause, well before a second has passed.
    assert!(is_unavailable(&rig, &second).await);
    settle().await;
    assert_eq!(
        rig.loader.calls(),
        calls + 1,
        "retried as the slot came free"
    );
    assert_eq!(served(&rig, &second).await.stale_until, None);
}

/// A request dropped while it waits for a slot, or while it holds one, leaves
/// no pause, no count and no taken slot behind.
#[tokio::test(start_paused = true)]
async fn a_request_dropped_in_the_queue_or_with_a_slot_leaves_nothing_behind() {
    let log = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    let rig = Rig::limited(1, 0);
    rig.loader.set(Reply::Hang);
    let holder = lookup(&rig, public(900));
    settle().await;
    let queued = lookup(&rig, backend(1));
    settle().await;
    assert_eq!(rig.loader.calls(), 1, "one reads, one waits");
    for dropped in [queued, holder] {
        dropped.abort();
        assert!(dropped.await.expect_err("aborted").is_cancelled());
    }
    rig.loader.set(Reply::Record);
    let before = Instant::now();
    served(&rig, &backend(1)).await;
    served(&rig, &public(900)).await;
    assert_eq!(Instant::now(), before, "the slot is free, no key is paused");
    assert_eq!(rig.loader.calls(), 3);
    for source in [ReadSource::Record, ReadSource::RecordQueue] {
        let failures = log.total(READ_FAILURES_TOTAL, &[("source", source.label())]);
        assert_eq!(failures, 0, "{source:?}");
    }
}
