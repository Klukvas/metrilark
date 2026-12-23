use super::*;
use axum::http::HeaderMap;
use http_body::{Frame, SizeHint};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

struct Probe {
    frames: VecDeque<Result<Frame<Bytes>, std::io::Error>>,
    polls: Arc<AtomicUsize>,
    dropped: Arc<AtomicBool>,
    hint: SizeHint,
}
impl HttpBody for Probe {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<NextProbeFrame> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        match self.frames.pop_front() {
            Some(frame) => Poll::Ready(Some(frame)),
            None => Poll::Pending,
        }
    }
    fn size_hint(&self) -> SizeHint {
        self.hint
    }
}
type NextProbeFrame = Option<Result<Frame<Bytes>, std::io::Error>>;
impl Drop for Probe {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}
fn probe(
    frames: Vec<Result<Frame<Bytes>, std::io::Error>>,
) -> (Probe, Arc<AtomicUsize>, Arc<AtomicBool>) {
    let polls = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicBool::new(false));
    (
        Probe {
            frames: frames.into(),
            polls: polls.clone(),
            dropped: dropped.clone(),
            hint: SizeHint::default(),
        },
        polls,
        dropped,
    )
}

#[test]
fn no_runtime_drops_unread_body_without_polling_or_panicking() {
    let (body, polls, dropped) = probe(vec![]);
    drop(unread(Body::new(body)));
    assert_eq!(polls.load(Ordering::SeqCst), 0);
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test(start_paused = true)]
async fn stalled_cleanup_exits_at_absolute_deadline_and_releases_body() {
    let (body, polls, dropped) = probe(vec![]);
    drop(unread(Body::new(body)));
    tokio::task::yield_now().await;
    assert_eq!(polls.load(Ordering::SeqCst), 1);
    tokio::time::advance(DRAIN_TIMEOUT - Duration::from_millis(1)).await;
    assert!(!dropped.load(Ordering::SeqCst));
    tokio::time::advance(Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test(start_paused = true)]
async fn cleanup_deadline_starts_at_drop_even_if_task_is_scheduled_later() {
    let (body, polls, dropped) = probe(vec![]);
    drop(unread(Body::new(body)));
    tokio::time::advance(DRAIN_TIMEOUT).await;
    tokio::task::yield_now().await;
    assert_eq!(polls.load(Ordering::SeqCst), 0);
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn known_oversized_body_is_dropped_without_cleanup() {
    let (mut body, polls, dropped) = probe(vec![]);
    body.hint.set_lower(BODY_LIMIT as u64 + 1);
    drop(unread(Body::new(body)));
    tokio::task::yield_now().await;
    assert_eq!(polls.load(Ordering::SeqCst), 0);
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn cleanup_stops_at_overflow_or_input_error_without_polling_tail() {
    for first in [
        Ok(Frame::data(Bytes::from(vec![0; BODY_LIMIT + 1]))),
        Err(std::io::Error::other("scripted body error")),
    ] {
        let (body, polls, dropped) =
            probe(vec![first, Ok(Frame::data(Bytes::from_static(b"tail")))]);
        drop(unread(Body::new(body)));
        tokio::task::yield_now().await;
        assert_eq!(polls.load(Ordering::SeqCst), 1);
        assert!(dropped.load(Ordering::SeqCst));
    }
}

#[tokio::test]
async fn bytes_already_read_reduce_cleanup_cap_and_frames_keep_trailers() {
    let mut trailers = HeaderMap::new();
    trailers.insert("x-test-trailer", "kept".parse().expect("header"));
    let (body, polls, dropped) = probe(vec![
        Ok(Frame::data(Bytes::from(vec![0; BODY_LIMIT - 1]))),
        Ok(Frame::trailers(trailers.clone())),
        Ok(Frame::data(Bytes::from_static(b"xx"))),
        Ok(Frame::data(Bytes::from_static(b"tail"))),
    ]);
    let mut body = unread(Body::new(body));
    assert_eq!(
        body.frame()
            .await
            .expect("frame")
            .expect("data")
            .into_data()
            .expect("bytes")
            .len(),
        BODY_LIMIT - 1
    );
    assert_eq!(
        body.frame()
            .await
            .expect("frame")
            .expect("trailers")
            .into_trailers()
            .expect("headers"),
        trailers
    );
    drop(body);
    tokio::task::yield_now().await;
    assert_eq!(polls.load(Ordering::SeqCst), 3);
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn observed_error_does_not_spawn_cleanup_or_read_tail() {
    let (body, polls, dropped) = probe(vec![
        Err(std::io::Error::other("scripted body error")),
        Ok(Frame::data(Bytes::from_static(b"tail"))),
    ]);
    let mut body = unread(Body::new(body));
    assert!(body.frame().await.expect("frame").is_err());
    drop(body);
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(polls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn fully_consumed_body_needs_no_background_cleanup() {
    let mut body = unread(Body::from(vec![0; BODY_LIMIT]));
    assert!(!body.is_end_stream());
    assert_eq!(
        body.frame()
            .await
            .expect("frame")
            .expect("data")
            .into_data()
            .expect("bytes")
            .len(),
        BODY_LIMIT
    );
    assert!(body.is_end_stream());
    assert!(!body.oversized);
    drop(body);
}

#[tokio::test]
async fn oversized_frame_disables_cleanup_without_claiming_eof() {
    let (body, polls, dropped) = probe(vec![Ok(Frame::data(Bytes::from(vec![0; BODY_LIMIT + 1])))]);
    let mut body = unread(Body::new(body));
    assert!(body.frame().await.expect("frame").is_ok());
    assert!(!body.is_end_stream());
    drop(body);
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(polls.load(Ordering::SeqCst), 1);
}

fn unread(body: Body) -> UnreadBody {
    UnreadBody::new(body, Arc::new(Semaphore::new(DRAIN_CAPACITY)))
}

#[tokio::test(start_paused = true)]
async fn cleanup_capacity_is_nonblocking_and_returns_after_completion_or_deadline() {
    let capacity = Arc::new(Semaphore::new(2));
    let (stalled, stalled_polls, stalled_drop) = probe(vec![]);
    let (failed, failed_polls, failed_drop) = probe(vec![Err(std::io::Error::other("input"))]);
    drop(UnreadBody::new(Body::new(stalled), capacity.clone()));
    drop(UnreadBody::new(Body::new(failed), capacity.clone()));
    assert_eq!(capacity.available_permits(), 0, "held before task polling");
    let (excess, excess_polls, excess_drop) = probe(vec![]);
    drop(UnreadBody::new(Body::new(excess), capacity.clone()));
    assert!(
        excess_drop.load(Ordering::SeqCst),
        "excess dropped synchronously"
    );
    assert_eq!(excess_polls.load(Ordering::SeqCst), 0);
    tokio::task::yield_now().await;
    assert_eq!(stalled_polls.load(Ordering::SeqCst), 1);
    assert_eq!(failed_polls.load(Ordering::SeqCst), 1);
    assert!(failed_drop.load(Ordering::SeqCst));
    assert_eq!(
        capacity.available_permits(),
        1,
        "completion returned capacity"
    );
    let (replacement, replacement_polls, replacement_drop) = probe(vec![]);
    drop(UnreadBody::new(Body::new(replacement), capacity.clone()));
    tokio::task::yield_now().await;
    assert_eq!(replacement_polls.load(Ordering::SeqCst), 1);
    assert_eq!(capacity.available_permits(), 0);
    tokio::time::advance(DRAIN_TIMEOUT).await;
    tokio::task::yield_now().await;
    assert!(stalled_drop.load(Ordering::SeqCst));
    assert!(replacement_drop.load(Ordering::SeqCst));
    assert_eq!(
        capacity.available_permits(),
        2,
        "deadlines returned capacity"
    );
}

#[test]
fn runtime_cancellation_releases_cleanup_permit_and_body() {
    let capacity = Arc::new(Semaphore::new(1));
    let (body, _, dropped) = probe(vec![]);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        drop(UnreadBody::new(Body::new(body), capacity.clone()));
        tokio::task::yield_now().await;
        assert_eq!(capacity.available_permits(), 0);
    });
    drop(runtime);
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(capacity.available_permits(), 1);
}
