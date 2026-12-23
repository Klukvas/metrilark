//! Bounded transport cleanup after an early response, outside overload handling.
use crate::validation::BODY_LIMIT;
use axum::{
    body::{Body, Bytes, HttpBody},
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use http_body_util::BodyExt;
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{sync::Semaphore, time::Instant};
#[cfg(test)]
mod tests;

// Absolute cleanup lifetime after drop, independent of the 8 s application read
// and Caddy's 10 s read_body deadline (ADR-0010 §7).
pub(super) const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
// Each ingestion router retains at most 256 unread bodies/tasks (up to the
// existing per-body byte cap). Excess rejections drop their body immediately;
// no request waits for transport cleanup capacity.
pub(super) const DRAIN_CAPACITY: usize = 256;
// `http-body` is only a dev dependency. This public future's output names its
// frame type through the existing `http-body-util` dependency, preserving data
// and trailers without adding a production dependency.
type NextFrame = <http_body_util::combinators::Frame<'static, Body> as Future>::Output;

pub(super) async fn include(
    State(cleanups): State<Arc<Semaphore>>,
    request: Request,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    next.run(Request::from_parts(
        parts,
        Body::new(UnreadBody::new(body, cleanups)),
    ))
    .await
}

struct UnreadBody {
    body: Body,
    remaining: usize,
    finished: bool,
    oversized: bool,
    cleanups: Arc<Semaphore>,
}
impl UnreadBody {
    fn new(body: Body, cleanups: Arc<Semaphore>) -> Self {
        Self {
            body,
            cleanups,
            remaining: BODY_LIMIT,
            finished: false,
            oversized: false,
        }
    }
}
// Keep the default unknown size hint: `SizeHint` has no production reexport in
// our existing dependencies. Ingestion reads frames and enforces its own cap.
impl HttpBody for UnreadBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<NextFrame> {
        let frame = Pin::new(&mut self.body).poll_frame(cx);
        match &frame {
            Poll::Ready(Some(Ok(frame))) => {
                let length = frame.data_ref().map_or(0, Bytes::len);
                if length > self.remaining {
                    self.oversized = true;
                }
                self.remaining = self.remaining.saturating_sub(length);
            }
            Poll::Ready(None | Some(Err(_))) => self.finished = true,
            Poll::Pending => {}
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.finished || self.body.is_end_stream()
    }
}

impl Drop for UnreadBody {
    fn drop(&mut self) {
        if self.finished
            || self.oversized
            || self.body.is_end_stream()
            || self.body.size_hint().lower() > self.remaining as u64
        {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Ok(permit) = self.cleanups.clone().try_acquire_owned() else {
            return;
        };
        let deadline = Instant::now() + DRAIN_TIMEOUT;
        let body = std::mem::take(&mut self.body);
        let remaining = self.remaining;
        // ADR-0010 §7: dropping an unread upstream request can produce a TCP
        // reset before Go's proxy consumes Rust's early response, yielding 502.
        // Caddy streams bodies (no buffering), caps them at 512 KiB and has a
        // 10 s read_body deadline. Discard only the bounded remainder, for at
        // most 2 s after drop, independently of the response/request timeout.
        // This retains no payload and takes no application body-budget permit;
        // the normal body::read still owns its 8 s deadline and reservations.
        runtime.spawn(async move {
            let _permit = permit;
            let _ = tokio::time::timeout_at(deadline, discard(body, remaining, deadline)).await;
        });
    }
}

async fn discard(mut body: Body, mut remaining: usize, deadline: Instant) {
    // Check even between ready frames: a stream of trailers/empty frames must
    // not keep the future ready forever and bypass timeout's next timer poll.
    while Instant::now() < deadline {
        let Some(frame) = body.frame().await else {
            break;
        };
        let Ok(frame) = frame else {
            break;
        };
        if let Some(data) = frame.data_ref() {
            let Some(left) = remaining.checked_sub(data.len()) else {
                break;
            };
            remaining = left;
        }
    }
}
