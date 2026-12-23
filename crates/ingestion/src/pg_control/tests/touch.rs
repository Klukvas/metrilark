//! Throttling of `backend_key_touch` on paused tokio time.
use super::super::touch::{
    IDLE_EVICTION, KeyTouches, SKIPPED_TOTAL, SWEEP_INTERVAL, Skip, TOUCH_INTERVAL, TOUCH_TIMEOUT,
    TRACKED_KEYS, TouchFailed, TouchSender,
};
use super::{advance, millis, secs, settle};
use crate::http::tests::recorder::CounterLog;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Clone, Copy, Debug)]
enum Answer {
    Ok,
    Fail,
    Hang,
    Panic,
}

#[derive(Debug)]
struct Recorder {
    answer: Mutex<Answer>,
    sent: Mutex<Vec<(Uuid, bool)>>,
}

impl Recorder {
    fn set(&self, answer: Answer) {
        *self.answer.lock().expect("answer") = answer;
    }
    fn sent(&self) -> Vec<(Uuid, bool)> {
        self.sent.lock().expect("sent").clone()
    }
}

impl TouchSender for Arc<Recorder> {
    async fn send(&self, key_id: Uuid, from_browser: bool) -> Result<(), TouchFailed> {
        self.sent.lock().expect("sent").push((key_id, from_browser));
        let answer = *self.answer.lock().expect("answer");
        match answer {
            Answer::Ok => Ok(()),
            Answer::Fail => Err(TouchFailed),
            Answer::Hang => std::future::pending().await,
            Answer::Panic => panic!("scripted touch panic"),
        }
    }
}

fn rig() -> (KeyTouches<Arc<Recorder>>, Arc<Recorder>) {
    let recorder = Arc::new(Recorder {
        answer: Mutex::new(Answer::Ok),
        sent: Mutex::new(Vec::new()),
    });
    (KeyTouches::new(recorder.clone()), recorder)
}

fn key(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

async fn use_key(touches: &KeyTouches<Arc<Recorder>>, n: u128, browser: bool) {
    touches.used(key(n), browser);
    settle().await;
}

#[tokio::test(start_paused = true)]
async fn the_first_use_is_sent_at_once_then_once_per_interval() {
    let (touches, recorder) = rig();
    use_key(&touches, 1, false).await;
    assert_eq!(recorder.sent(), vec![(key(1), false)]);
    for _ in 0..10 {
        advance(TOUCH_INTERVAL / 20).await;
        use_key(&touches, 1, false).await;
    }
    assert_eq!(recorder.sent().len(), 1, "inside the interval nothing goes");
    advance(TOUCH_INTERVAL / 2).await;
    use_key(&touches, 1, false).await;
    assert_eq!(recorder.sent(), vec![(key(1), false), (key(1), false)]);
    // Keys are throttled apart: another key is not held back by the first.
    use_key(&touches, 2, false).await;
    assert_eq!(recorder.sent().last(), Some(&(key(2), false)));
}

#[tokio::test(start_paused = true)]
async fn a_browser_use_inside_the_interval_is_flushed_once_at_its_end() {
    let (touches, recorder) = rig();
    use_key(&touches, 1, false).await;
    advance(millis(1000)).await;
    for _ in 0..5 {
        use_key(&touches, 1, true).await;
        use_key(&touches, 1, false).await;
    }
    assert_eq!(recorder.sent().len(), 1, "no send before the interval ends");
    advance(TOUCH_INTERVAL - millis(1000) - millis(1)).await;
    assert_eq!(recorder.sent().len(), 1);
    advance(millis(1)).await;
    assert_eq!(recorder.sent(), vec![(key(1), false), (key(1), true)]);
    // Delivered: nothing more is pending, so no further timer fires.
    advance(TOUCH_INTERVAL * 3).await;
    assert_eq!(recorder.sent().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_failed_send_keeps_the_browser_signal_until_one_succeeds() {
    let (touches, recorder) = rig();
    recorder.set(Answer::Fail);
    use_key(&touches, 1, true).await;
    assert_eq!(recorder.sent(), vec![(key(1), true)]);
    // The failure is skipped, not retried at once; the signal waits.
    advance(TOUCH_INTERVAL - millis(1)).await;
    assert_eq!(recorder.sent().len(), 1);
    advance(millis(1)).await;
    assert_eq!(recorder.sent().len(), 2, "the pending signal is flushed");
    recorder.set(Answer::Ok);
    advance(TOUCH_INTERVAL).await;
    assert_eq!(recorder.sent(), vec![(key(1), true); 3]);
    advance(TOUCH_INTERVAL * 3).await;
    assert_eq!(recorder.sent().len(), 3, "delivered: the timer is gone");
    // A plain stamp that fails is not retried until the next use.
    recorder.set(Answer::Fail);
    use_key(&touches, 1, false).await;
    advance(TOUCH_INTERVAL * 3).await;
    assert_eq!(recorder.sent().len(), 4);
}

#[tokio::test(start_paused = true)]
async fn one_send_at_a_time_and_a_hung_send_ends_at_its_timeout() {
    let (touches, recorder) = rig();
    recorder.set(Answer::Hang);
    use_key(&touches, 1, false).await;
    // The slot is taken: a plain stamp of another key is skipped...
    use_key(&touches, 2, false).await;
    // ...but a browser signal waits for the slot.
    use_key(&touches, 3, true).await;
    assert_eq!(recorder.sent(), vec![(key(1), false)]);
    recorder.set(Answer::Ok);
    advance(TOUCH_TIMEOUT).await;
    assert_eq!(recorder.sent(), vec![(key(1), false), (key(3), true)]);
    use_key(&touches, 2, false).await;
    assert_eq!(recorder.sent().last(), Some(&(key(2), false)));
}

#[tokio::test(start_paused = true)]
async fn the_state_is_bounded_and_idle_keys_make_room() {
    let (touches, recorder) = rig();
    for n in 0..TRACKED_KEYS as u128 {
        touches.used(key(n), false);
        settle().await;
    }
    assert_eq!(recorder.sent().len(), TRACKED_KEYS);
    use_key(&touches, u128::MAX, false).await;
    assert_eq!(recorder.sent().len(), TRACKED_KEYS, "no room: not stamped");
    advance(IDLE_EVICTION).await;
    use_key(&touches, u128::MAX, false).await;
    assert_eq!(recorder.sent().last(), Some(&(key(u128::MAX), false)));
}

fn skips(log: &CounterLog, reason: Skip) -> u64 {
    log.total(SKIPPED_TOTAL, &[("reason", reason.label())])
}

/// Before the guard the panic left the key owned for good: never stamped
/// again, never evicted.
#[tokio::test(start_paused = true)]
async fn a_panicking_send_releases_its_key_and_keeps_the_browser_signal() {
    let (touches, recorder) = rig();
    recorder.set(Answer::Panic);
    use_key(&touches, 1, true).await;
    assert_eq!(recorder.sent().len(), 1);
    recorder.set(Answer::Ok);
    advance(TOUCH_INTERVAL).await;
    use_key(&touches, 1, false).await;
    assert_eq!(
        recorder.sent(),
        vec![(key(1), true), (key(1), true)],
        "sent again, the browser signal kept"
    );
}

#[tokio::test(start_paused = true)]
async fn every_stamp_that_does_not_go_out_is_counted_by_reason() {
    let log = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    let (touches, recorder) = rig();
    recorder.set(Answer::Fail);
    use_key(&touches, 1, false).await;
    assert_eq!(skips(&log, Skip::Failed), 1);
    recorder.set(Answer::Hang);
    use_key(&touches, 2, false).await;
    use_key(&touches, 3, false).await;
    assert_eq!(skips(&log, Skip::Busy), 1);
    advance(TOUCH_TIMEOUT).await;
    assert_eq!(skips(&log, Skip::Failed), 2, "the hung send timed out");
    assert_eq!(skips(&log, Skip::Untracked), 0);
}

/// Before the throttle every new key swept the full table under the lock.
#[tokio::test(start_paused = true)]
async fn a_full_table_is_swept_at_most_once_per_interval() {
    let log = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    let (touches, recorder) = rig();
    for n in 0..TRACKED_KEYS as u128 {
        touches.used(key(n), false);
        settle().await;
    }
    advance(IDLE_EVICTION - secs(30)).await;
    use_key(&touches, u128::MAX, true).await;
    assert_eq!(skips(&log, Skip::Untracked), 1, "swept: nothing idle yet");
    advance(secs(30)).await;
    use_key(&touches, u128::MAX - 1, false).await;
    assert_eq!(
        skips(&log, Skip::Untracked),
        2,
        "idle now, but swept 30 s ago"
    );
    advance(SWEEP_INTERVAL - secs(30)).await;
    use_key(&touches, u128::MAX - 2, false).await;
    assert_eq!(skips(&log, Skip::Untracked), 2);
    assert_eq!(recorder.sent().last(), Some(&(key(u128::MAX - 2), false)));
}

#[test]
fn skip_reasons_are_a_closed_set() {
    let labels: HashSet<_> = Skip::ALL.iter().map(|skip| skip.label()).collect();
    assert_eq!(labels, HashSet::from(["failed", "busy", "untracked"]));
}
