//! The line protocol of a rejoin session (decision 2026-12-18 (1)): the
//! node's `metrilark-host rejoin-session` holds the slot's `host.lock` for
//! the whole run and answers reads and replaces of `host.record` over its
//! stdin/stdout, one JSON frame per line, each line capped like the actor
//! sockets. The record travels in its own strict text encoding.

use serde::{Deserialize, Serialize};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt as _, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _,
};
use uuid::Uuid;

/// The longest frame, newline included; a record is well under 1 KiB.
pub const MAX_FRAME: usize = 8 * 1024;

/// From the operator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Read,
    /// `record`: `HostRecord::encode` of the new record.
    Replace {
        record: String,
    },
}

/// From the node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case", deny_unknown_fields)]
pub enum Response {
    /// The lock is held for this slot and operation.
    Ready { slot: String, operation: Uuid },
    /// `None`: the slot has no record.
    Record {
        // Only an explicit null proves absence. A missing field is a
        // malformed answer and must stop a resume from a saved snapshot.
        #[serde(deserialize_with = "serde::Deserialize::deserialize")]
        record: Option<String>,
    },
    /// Durable on the node.
    Replaced,
    /// A static code; the session goes on.
    Refused { code: String },
}

/// Why a frame could not be read or written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The peer closed or the transport failed.
    Lost,
    /// Longer than [`MAX_FRAME`], not UTF-8 or not a frame.
    Malformed,
}

/// The next frame; `Ok(None)` at a clean end of the stream.
pub async fn read_frame<T: for<'de> Deserialize<'de>>(
    reader: &mut (impl AsyncBufRead + Unpin),
) -> Result<Option<T>, FrameError> {
    let mut line = Vec::new();
    let read = reader
        .take(MAX_FRAME as u64)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|_| FrameError::Lost)?;
    if read == 0 {
        return Ok(None);
    }
    if line.pop() != Some(b'\n') {
        // Capped before its newline, or cut off by the peer.
        return Err(if read == MAX_FRAME {
            FrameError::Malformed
        } else {
            FrameError::Lost
        });
    }
    serde_json::from_slice(&line)
        .map(Some)
        .map_err(|_| FrameError::Malformed)
}

/// One frame and its newline, flushed.
pub async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &impl Serialize,
) -> Result<(), FrameError> {
    let mut line = serde_json::to_vec(frame).map_err(|_| FrameError::Malformed)?;
    line.push(b'\n');
    if line.len() > MAX_FRAME {
        return Err(FrameError::Malformed);
    }
    writer
        .write_all(&line)
        .await
        .map_err(|_| FrameError::Lost)?;
    writer.flush().await.map_err(|_| FrameError::Lost)
}

#[cfg(test)]
mod tests {
    use super::{FrameError, Response, read_frame};

    #[tokio::test]
    async fn only_an_explicit_null_proves_a_missing_record() {
        let mut missing = b"{\"frame\":\"record\"}\n".as_slice();
        let mut empty = b"{\"frame\":\"record\",\"record\":null}\n".as_slice();
        assert_eq!(
            read_frame::<Response>(&mut missing).await,
            Err(FrameError::Malformed)
        );
        assert_eq!(
            read_frame::<Response>(&mut empty).await,
            Ok(Some(Response::Record { record: None }))
        );
    }
}
