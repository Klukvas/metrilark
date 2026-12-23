//! Newline-delimited JSON frames between the producer and the actor. Every
//! frame is bounded; a refusal carries only a closed `seed_*` code.
use super::super::stream::Record;
use super::super::types::{Binding, Closed, Cursor, MAX_BUFFER_BYTES, Receipt};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

/// One record plus its frame; a page of records plus its receipt.
pub(super) const MAX_REQUEST_BYTES: usize = MAX_BUFFER_BYTES + 64 * 1024;
pub(super) const MAX_RESPONSE_BYTES: usize = 2 * MAX_BUFFER_BYTES;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Hello {
        operation_id: Uuid,
        dataset_id: Uuid,
        activation_id: Uuid,
    },
    Put {
        binding: Binding,
    },
    Record {
        record: Box<Record>,
    },
    /// The producer's stream failed: the reservation stays partial.
    Abort,
    End {
        cursor: Cursor,
    },
    ReadSlot {
        binding: Binding,
        offset: u64,
    },
    ReadReceipt {
        receipt: Box<Receipt>,
        offset: u64,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Response {
    Ready,
    Receipt {
        receipt: Receipt,
    },
    Page {
        receipt: Receipt,
        records: Vec<Record>,
        next_offset: u64,
        complete: bool,
    },
    Absent,
    Refused {
        code: String,
    },
}

impl Response {
    pub fn refused(reason: &Closed) -> Self {
        Self::Refused {
            code: reason.to_string(),
        }
    }
}

/// The closed reasons the actor may return; anything else is a session failure.
pub(super) fn closed_from_code(code: &str) -> Closed {
    [
        Closed::Envelope,
        Closed::Partial,
        Closed::Conflict,
        Closed::Cap,
        Closed::Provenance,
        Closed::Scope,
    ]
    .into_iter()
    .find(|reason| reason.to_string() == code)
    .unwrap_or(Closed::Session)
}

pub(super) async fn write_frame<W, T>(writer: &mut W, frame: &T) -> Result<(), Closed>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let mut bytes = serde_json::to_vec(frame).map_err(|_| Closed::Envelope)?;
    bytes.push(b'\n');
    writer
        .write_all(&bytes)
        .await
        .map_err(|_| Closed::Session)?;
    writer.flush().await.map_err(|_| Closed::Session)
}

/// `None` at a clean end of stream; a frame over `limit` bytes is refused
/// without reading the rest of it into memory.
pub(super) async fn read_frame<R, T>(reader: &mut R, limit: usize) -> Result<Option<T>, Closed>
where
    R: AsyncBufRead + Unpin,
    T: for<'de> Deserialize<'de>,
{
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await.map_err(|_| Closed::Session)?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err(Closed::Session)
            };
        }
        let (chunk, done) = match available.iter().position(|byte| *byte == b'\n') {
            Some(end) => (&available[..=end], true),
            None => (available, false),
        };
        if line.len() + chunk.len() > limit {
            return Err(Closed::Cap);
        }
        line.extend_from_slice(chunk);
        let used = chunk.len();
        reader.consume(used);
        if done {
            return serde_json::from_slice(&line)
                .map(Some)
                .map_err(|_| Closed::Envelope);
        }
    }
}
