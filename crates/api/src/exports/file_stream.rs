//! The body of `downloadExport`: the decrypted zip in parts of at most
//! [`MAX_RANGE_BYTES`], each read and authenticated before it is sent, and
//! the per-user stream count it holds until the body is dropped — at the
//! end, on a broken connection, or on an error mid-stream (decision D-15).
use axum::body::Bytes;
use http_body::{Body, Frame, SizeHint};
use metrilark_storage::export_store::{
    ExportKey, ExportObjectKey, ExportObjects, ExportStoreError, MAX_RANGE_BYTES, read_range,
};
use std::collections::HashMap;
use std::future::Future;
use std::ops::Range;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use uuid::Uuid;

/// Downloads one user may run at once on this API process (D-15).
pub(super) const MAX_STREAMS: usize = 2;

/// Streams in flight per user on this process.
#[derive(Debug, Default)]
pub(super) struct StreamCounts(Mutex<HashMap<Uuid, usize>>);

impl StreamCounts {
    /// One more stream of `user`, or none when they already run the most.
    pub(super) fn take(self: &Arc<Self>, user: Uuid) -> Option<StreamSlot> {
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let count = counts.entry(user).or_default();
        if *count >= MAX_STREAMS {
            return None;
        }
        *count += 1;
        Some(StreamSlot {
            counts: self.clone(),
            user,
        })
    }
}

/// A stream's place in [`StreamCounts`]; dropping it frees the place.
#[derive(Debug)]
pub(super) struct StreamSlot {
    counts: Arc<StreamCounts>,
    user: Uuid,
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        let mut counts = self.counts.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = counts.get_mut(&self.user) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.user);
            }
        }
    }
}

/// An opened export file: where its object is, its sizes and its key.
pub(super) struct ExportFile {
    pub objects: Arc<dyn ExportObjects>,
    pub object: ExportObjectKey,
    pub object_size: u64,
    pub plaintext_size: u64,
    pub key: ExportKey,
}

impl ExportFile {
    /// The part of `range` that starts it: at most [`MAX_RANGE_BYTES`].
    pub(super) fn first_part(range: &Range<u64>) -> Range<u64> {
        range.start..range.end.min(range.start.saturating_add(MAX_RANGE_BYTES))
    }

    pub(super) async fn read(&self, range: Range<u64>) -> Result<Vec<u8>, ExportStoreError> {
        read_range(
            self.objects.as_ref(),
            &self.object,
            self.object_size,
            self.plaintext_size,
            &self.key,
            range,
        )
        .await
    }
}

type PartRead = Pin<Box<dyn Future<Output = Result<Vec<u8>, ExportStoreError>> + Send>>;

/// The response body: the first part, already read, then the rest of
/// `next..end` part by part.
pub(super) struct FileStream {
    file: Arc<ExportFile>,
    first: Option<Bytes>,
    next: u64,
    end: u64,
    reading: Option<PartRead>,
    _slot: StreamSlot,
}

impl FileStream {
    pub(super) fn new(
        file: Arc<ExportFile>,
        first: Vec<u8>,
        range: Range<u64>,
        slot: StreamSlot,
    ) -> Self {
        let next = range.start.saturating_add(first.len() as u64);
        Self {
            file,
            first: Some(Bytes::from(first)),
            next,
            end: range.end,
            reading: None,
            _slot: slot,
        }
    }

    fn remaining(&self) -> u64 {
        let first = self.first.as_ref().map_or(0, |bytes| bytes.len() as u64);
        first + self.end.saturating_sub(self.next)
    }
}

impl Body for FileStream {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        if let Some(first) = this.first.take() {
            return Poll::Ready(Some(Ok(Frame::data(first))));
        }
        if this.next >= this.end {
            return Poll::Ready(None);
        }
        let range = ExportFile::first_part(&(this.next..this.end));
        let file = this.file.clone();
        let reading = this
            .reading
            .get_or_insert_with(|| Box::pin(async move { file.read(range).await }));
        match reading.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(bytes)) => {
                this.reading = None;
                this.next = this.next.saturating_add(bytes.len() as u64);
                Poll::Ready(Some(Ok(Frame::data(Bytes::from(bytes)))))
            }
            Poll::Ready(Err(error)) => {
                // The status and Content-Length are gone: the connection is
                // cut, so the client never takes a short zip for a whole one.
                this.reading = None;
                this.next = this.end;
                tracing::error!(target: "metrilark_api::exports", code = "export_download_aborted", error = error.code(), "export download aborted");
                Poll::Ready(Some(Err(std::io::Error::other(error.code()))))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.remaining() == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.remaining())
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_STREAMS, StreamCounts};
    use std::sync::Arc;
    use uuid::Uuid;

    #[test]
    fn a_user_holds_at_most_two_streams_and_a_dropped_one_frees_its_place() {
        let counts = Arc::new(StreamCounts::default());
        let user = Uuid::new_v4();
        let held: Vec<_> = (0..MAX_STREAMS)
            .map(|_| counts.take(user).expect("a free place"))
            .collect();
        assert!(counts.take(user).is_none());
        assert!(counts.take(Uuid::new_v4()).is_some(), "per user");
        drop(held);
        assert!(counts.take(user).is_some());
    }
}
