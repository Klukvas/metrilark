//! Stale-if-error through the router (ADR-0001 §13): what the adapter marks
//! stale reaches the writer with the stale deadline, a backend key never does,
//! and the second phase after the body picks the call by channel.
use super::{super::*, support::*};
use crate::SourceClass;
use axum::body::{Body, Bytes};
use chrono::Duration;
use http_body::{Body as HttpBody, Frame};
use std::{
    pin::Pin,
    task::{Context, Poll},
};

/// A record sent `age` seconds ago by both clocks and marked stale until
/// `until` seconds from now.
fn stale(source: SourceClass, age: u64, until: i64) -> Resolved {
    Resolved {
        fetched_at: Instant::now() - std::time::Duration::from_secs(age),
        fetched_at_utc: now() - Duration::seconds(age as i64),
        stale_until: Some(now() + Duration::seconds(until)),
        ..resolved(source)
    }
}

#[tokio::test(start_paused = true)]
async fn a_stale_public_record_reaches_the_writer_with_its_stale_deadline() {
    let h = Harness::with(stale(SourceClass::PublicBrowser, 100, 260));
    let (status, _, _) = h.send(event()).await;
    assert!((200..300).contains(&status), "{status}");
    assert_eq!(h.writer.calls(), 1);
    let inputs = h.writer.inputs.lock().expect("inputs");
    assert_eq!(
        inputs[0].context.cp_valid_until,
        now() + Duration::seconds(260)
    );
}

#[tokio::test(start_paused = true)]
async fn a_stale_mark_on_a_backend_record_is_503() {
    let h = Harness::with(stale(SourceClass::TrustedServer, 1, 300));
    let (status, headers, _) = h.send(event()).await;
    assert_eq!(status, 503);
    assert_eq!(headers["retry-after"], "5");
    assert_eq!(h.writer.calls(), 0);
}

/// Moves the fake control-plane clock past the TTL while the body is read.
struct ExpiringBody {
    expire: Option<Box<dyn FnOnce() + Send>>,
}
impl HttpBody for ExpiringBody {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        Poll::Ready(self.expire.take().map(|expire| {
            expire();
            Ok(Frame::data(Bytes::from(event().to_string())))
        }))
    }
}

#[tokio::test(start_paused = true)]
async fn after_the_body_public_looks_up_and_backend_refreshes() {
    for (source, lookups, refreshes) in [
        (SourceClass::PublicBrowser, 2, 0),
        (SourceClass::TrustedServer, 2, 1),
    ] {
        let h = Harness::new(source);
        let control = h.control.clone();
        let body = Body::new(ExpiringBody {
            expire: Some(Box::new(move || {
                control.set_now(now() + Duration::seconds(61))
            })),
        });
        let (status, _, _) = call(&h.router, request(source, body)).await;
        assert_eq!(status, 503, "{source:?}");
        // The fake's `refresh` falls back to its `lookup`, counted there too.
        assert_eq!(h.control.lookups(), lookups, "{source:?}");
        assert_eq!(h.control.refreshes(), refreshes, "{source:?}");
        assert_eq!(h.writer.calls(), 0);
    }
}
