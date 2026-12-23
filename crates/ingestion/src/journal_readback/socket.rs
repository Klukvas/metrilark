//! The readback actor behind its socket unit (4-08 S19a; `actor_socket`).
//!
//! One connection is one run. The worker writes one line
//! `{"operation_id":"<uuid>","phase":"<phase>"}` and the actor answers one
//! header line `{"exit_code":N,"receipt_bytes":M}` followed by exactly M
//! receipt bytes, then closes. The exit codes are the command's (`Exit`); a
//! receipt travels only with 0 (pass) and 1 (fail). Before anything else the
//! peer must be the worker uid (`SO_PEERCRED`).
use super::argv::{self, Request};
use super::config::{ConfigError, NodeSlot, checked_path, load};
use super::receipt::MAX_RECEIPT_BYTES;
use super::run::{Exit, Refusal, actor};
use crate::actor_socket::{READBACK_ACTOR, slot_config_path};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;

/// A request line: a UUID, a phase, the braces and the newline.
pub const MAX_REQUEST_BYTES: usize = 256;
/// A header line.
pub const MAX_HEADER_BYTES: usize = 128;
/// A peer that does not send its request in this time loses the run.
const REQUEST_WAIT: Duration = Duration::from_secs(10);
/// After the answer, how long unread input is waited for before the close.
const DISCARD_WAIT: Duration = Duration::from_secs(2);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireRequest {
    operation_id: String,
    phase: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub exit_code: i32,
    pub receipt_bytes: usize,
}

/// The request line the worker sends, without the newline.
pub fn request_line(request: Request) -> Vec<u8> {
    let mut line = serde_json::to_vec(&WireRequest {
        operation_id: request.operation_id.hyphenated().to_string(),
        phase: request.phase.as_str().to_owned(),
    })
    .unwrap_or_default();
    line.push(b'\n');
    line
}

/// The same closed rules as the command line: canonical UUID, fixed phase.
pub fn parse_request(line: &[u8]) -> Option<Request> {
    let request: WireRequest = serde_json::from_slice(line).ok()?;
    argv::parse([request.operation_id, request.phase])
}

/// One line of at most `max` bytes, without its newline; `None` past it or
/// at an early end.
pub async fn read_line<R: AsyncBufRead + Unpin>(reader: R, max: usize) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let limit = u64::try_from(max).ok()?.saturating_add(1);
    reader.take(limit).read_until(b'\n', &mut line).await.ok()?;
    (line.pop() == Some(b'\n') && line.len() < max).then_some(line)
}

/// Header, then the receipt bytes.
async fn answer<W: AsyncWrite + Unpin>(writer: &mut W, exit: i32, receipt: &[u8]) -> bool {
    let header = Header {
        exit_code: exit,
        receipt_bytes: receipt.len(),
    };
    let Ok(mut line) = serde_json::to_vec(&header) else {
        return false;
    };
    line.push(b'\n');
    writer.write_all(&line).await.is_ok()
        && writer.write_all(receipt).await.is_ok()
        && writer.shutdown().await.is_ok()
}

/// The configuration file of `slot`; a `test-hooks` build may redirect it
/// outside production, as for the command (`config::config_path`).
fn config_file(slot: NodeSlot) -> Result<PathBuf, ConfigError> {
    #[cfg(feature = "test-hooks")]
    if let Ok(path) = std::env::var(super::config::TEST_CONFIG_ENV) {
        return match std::env::var("METRILARK__ENV").as_deref() {
            Ok("production") | Err(_) => Err(ConfigError("config_test_override_refused")),
            Ok(_) => checked_path(&path).ok_or(ConfigError("config_path")),
        };
    }
    checked_path(&slot_config_path(READBACK_ACTOR, slot)).ok_or(ConfigError("config_path"))
}

/// One run for the peer on `stream`, which must have `peer_uid`
/// (`actor_socket::expected_peer_uid`). Returns the exit code it answered.
pub async fn serve(
    stream: UnixStream,
    slot: NodeSlot,
    euid: u32,
    peer_uid: Result<u32, &'static str>,
) -> Result<i32, Refusal> {
    let refusal = match stream.peer_cred() {
        Ok(peer) if peer_uid == Ok(peer.uid()) => None,
        _ => Some(Refusal {
            exit: Exit::Identity,
            code: "peer_uid",
        }),
    };
    let (reader, mut writer) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(reader);
    let outcome = match refusal {
        Some(refusal) => Err(refusal),
        None => run_request(&mut reader, slot, euid).await,
    };
    let (exit, receipt, refused) = match outcome {
        Ok(outcome) => {
            let exit = if outcome.passed {
                Exit::Pass
            } else {
                Exit::Fail
            };
            (exit as i32, outcome.receipt, None)
        }
        Err(refusal) => (refusal.exit as i32, Vec::new(), Some(refusal)),
    };
    if !answer(&mut writer, exit, &receipt).await {
        return Err(Refusal {
            exit: Exit::Unavailable,
            code: "socket_write",
        });
    }
    discard_unread(reader.into_inner()).await;
    refused.map_or(Ok(exit), Err)
}

/// Linux resets a Unix stream that is closed with unread input, and the
/// peer then reads `ECONNRESET` instead of the end after the answer (macOS
/// does not). Once the answer is out, input that was never parsed (a refused
/// peer's request) is discarded so the peer sees a clean end on both
/// systems. `socket` is the raw read half, not the request's buffered
/// reader: what that buffer already holds has left the socket, and the
/// `take` then bounds the reads from the socket itself to
/// `MAX_REQUEST_BYTES`, within `DISCARD_WAIT`.
async fn discard_unread<R: tokio::io::AsyncRead + Unpin>(socket: R) {
    let limit = u64::try_from(MAX_REQUEST_BYTES).unwrap_or(u64::MAX);
    let drained = tokio::time::timeout(
        DISCARD_WAIT,
        tokio::io::copy(&mut socket.take(limit), &mut tokio::io::sink()),
    )
    .await;
    // The answer is already sent; a peer that stalls or errors here only
    // loses its clean end, so there is nothing left to report.
    drop(drained);
}

async fn run_request<R: AsyncBufRead + Unpin>(
    reader: R,
    slot: NodeSlot,
    euid: u32,
) -> Result<super::run::Outcome, Refusal> {
    let usage = Refusal {
        exit: Exit::Usage,
        code: "usage",
    };
    let line = tokio::time::timeout(REQUEST_WAIT, read_line(reader, MAX_REQUEST_BYTES))
        .await
        .map_err(|_| usage)?
        .ok_or(usage)?;
    let request = parse_request(&line).ok_or(usage)?;
    let config = config_file(slot)
        .and_then(|path| load(&path, euid))
        .and_then(|config| {
            (config.node_slot == slot)
                .then_some(config)
                .ok_or(ConfigError("config_slot"))
        })
        .map_err(|error| Refusal {
            exit: Exit::Config,
            code: error.0,
        })?;
    actor(request, &config, euid).await
}

/// The client side: send `request`, read the header and the receipt. A
/// connection that ends early is `actor_unavailable` (the lifecycle retries
/// a silent standby, Q2); an answer outside the framing is `actor_protocol`,
/// a wrong answer.
pub async fn call(stream: UnixStream, request: Request) -> Result<(i32, Vec<u8>), &'static str> {
    const UNAVAILABLE: &str = "actor_unavailable";
    const PROTOCOL: &str = "actor_protocol";
    let (reader, mut writer) = stream.into_split();
    writer
        .write_all(&request_line(request))
        .await
        .map_err(|_| UNAVAILABLE)?;
    let mut reader = tokio::io::BufReader::new(reader);
    if reader.fill_buf().await.map_err(|_| UNAVAILABLE)?.is_empty() {
        return Err(UNAVAILABLE);
    }
    let header = read_line(&mut reader, MAX_HEADER_BYTES)
        .await
        .and_then(|line| serde_json::from_slice::<Header>(&line).ok())
        .ok_or(PROTOCOL)?;
    if header.receipt_bytes > MAX_RECEIPT_BYTES
        || (header.receipt_bytes > 0 && !matches!(header.exit_code, 0 | 1))
    {
        return Err(PROTOCOL);
    }
    let mut receipt = vec![0; header.receipt_bytes];
    reader
        .read_exact(&mut receipt)
        .await
        .map_err(|_| UNAVAILABLE)?;
    let mut rest = [0_u8; 1];
    match reader.read(&mut rest).await {
        Ok(0) => Ok((header.exit_code, receipt)),
        _ => Err(PROTOCOL),
    }
}

#[cfg(test)]
#[path = "socket_tests.rs"]
mod tests;
