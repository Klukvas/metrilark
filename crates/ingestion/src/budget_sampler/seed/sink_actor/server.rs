//! The actor process: one authenticated session over its stdin socket.
use super::super::types::{ArtifactKind, Binding, Closed, Receipt};
use super::config::{SinkConfig, config_path, load};
use super::store::{BodyReader, SeedStore, Slot};
use super::wire::{MAX_REQUEST_BYTES, Request, Response, read_frame, write_frame};
use std::time::Duration;
use tokio::io::{AsyncWrite, BufReader};
use tokio::net::UnixStream;
use tokio::time::Instant;
use uuid::Uuid;

/// A producer that stays silent this long loses the session.
const IDLE: Duration = Duration::from_secs(30 * 60);
/// A socket-unit session lasts at most this long, however its silences
/// add up. It stays below the seed-sink units' `TimeoutStartSec=90min`
/// (infra, 4-09 S18: one IDLE plus ~34 min for 1 GiB at 2 MiB/s, with
/// margin) so the session ends here, cleanly, before systemd kills it
/// mid-write; change both together.
pub const SESSION_LIMIT: Duration = Duration::from_secs(80 * 60);
/// The refusal a session past [`SESSION_LIMIT`] ends with.
pub const SESSION_DEADLINE: &str = "seed_session_deadline";
/// How long that last refusal may take to write, after the limit: still
/// far below the unit's timeout.
const REFUSAL_GRACE: Duration = Duration::from_secs(5);

/// Why a socket-unit session ended without the producer closing it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEnd {
    Closed(Closed),
    /// [`SESSION_LIMIT`] passed; any open slot was abandoned.
    Deadline,
}
#[cfg(feature = "test-hooks")]
pub const TEST_SAME_UID_ENV: &str = "METRILARK_TEST_SEED_SINK_SAME_UID";

/// What the launcher bound this invocation to. `producer_pid` is 0 for a
/// socket-unit session, which has no pid binding (`serve_socket`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expected {
    pub operation_id: Uuid,
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub producer_pid: i32,
    pub producer_uid: u32,
}

impl Expected {
    fn writes(&self, binding: &Binding) -> bool {
        binding.operation_id == self.operation_id
            && binding.target.dataset_id == self.dataset_id
            && binding.target.activation_id == self.activation_id
    }
}

/// Spawned by the producer (`Launcher`): peer pid and uid, the exact
/// challenge, then requests until the producer closes its end.
pub async fn serve(
    stream: UnixStream,
    expected: Expected,
    store: &SeedStore,
) -> Result<(), Closed> {
    let peer = stream.peer_cred().map_err(|_| Closed::Session)?;
    if peer.pid() != Some(expected.producer_pid) || peer.uid() != expected.producer_uid {
        return Err(Closed::Session);
    }
    session(stream, Some(expected), expected.producer_uid, store, None).await
}

/// Accepted by the slot's socket unit (4-08 S19a, decision 2026-12-17): the
/// producer runs in the worker container, whose pids are not this host's, so
/// only the peer uid binds it; the socket is 0660 to the worker group and
/// mounted into the worker only (infra-policy `actor-sockets`). Its `Hello`
/// names the session, every later binding must match it.
///
/// The whole session is bounded by `limit` ([`SESSION_LIMIT`] in the
/// unit): past it the open slot is abandoned like an `Abort`, the producer
/// gets [`SESSION_DEADLINE`] and the session ends.
pub async fn serve_socket(
    stream: UnixStream,
    producer_uid: u32,
    store: &SeedStore,
    limit: Duration,
) -> Result<(), SessionEnd> {
    let peer = stream
        .peer_cred()
        .map_err(|_| SessionEnd::Closed(Closed::Session))?;
    if peer.uid() != producer_uid {
        return Err(SessionEnd::Closed(Closed::Session));
    }
    let deadline = Instant::now() + limit;
    let (reader, mut writer) = stream.into_split();
    match exchange(
        reader,
        &mut writer,
        None,
        producer_uid,
        store,
        Some(deadline),
        None,
    )
    .await
    {
        Err(_) if Instant::now() >= deadline => {
            let refused = Response::Refused {
                code: SESSION_DEADLINE.to_owned(),
            };
            // Best effort: the producer may be gone or not reading; the slot
            // is abandoned anyway.
            let _ = tokio::time::timeout(REFUSAL_GRACE, write_frame(&mut writer, &refused)).await;
            Err(SessionEnd::Deadline)
        }
        result => result.map_err(SessionEnd::Closed),
    }
}

/// `bound`: the ids the launcher passed; `None` takes them from the `Hello`.
async fn session(
    stream: UnixStream,
    bound: Option<Expected>,
    producer_uid: u32,
    store: &SeedStore,
    deadline: Option<Instant>,
) -> Result<(), Closed> {
    let (reader, mut writer) = stream.into_split();
    exchange(
        reader,
        &mut writer,
        bound,
        producer_uid,
        store,
        deadline,
        None,
    )
    .await
}

pub(super) async fn exchange(
    reader: tokio::net::unix::OwnedReadHalf,
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    bound: Option<Expected>,
    producer_uid: u32,
    store: &SeedStore,
    deadline: Option<Instant>,
    certified: Option<super::certified::Reserved>,
) -> Result<(), Closed> {
    let mut reader = BufReader::new(reader);
    let expected = match (next(&mut reader, deadline).await?, bound) {
        (
            Some(Request::Hello {
                operation_id,
                dataset_id,
                activation_id,
            }),
            Some(expected),
        ) if (operation_id, dataset_id, activation_id)
            == (
                expected.operation_id,
                expected.dataset_id,
                expected.activation_id,
            ) =>
        {
            expected
        }
        (
            Some(Request::Hello {
                operation_id,
                dataset_id,
                activation_id,
            }),
            None,
        ) if [operation_id, dataset_id, activation_id]
            .iter()
            .all(|id| !id.is_nil()) =>
        {
            Expected {
                operation_id,
                dataset_id,
                activation_id,
                producer_pid: 0,
                producer_uid,
            }
        }
        _ => return Err(Closed::Session),
    };
    send(writer, &Response::Ready, deadline).await?;
    let mut session = Session {
        expected,
        store,
        body: None,
        deadline,
        certified,
    };
    while let Some(request) = next(&mut reader, deadline).await? {
        let response = match request {
            Request::Put { binding } => match session.reserve(&binding) {
                Ok(slot) => {
                    if let Err(reason) = send(writer, &Response::Ready, deadline).await {
                        // A reservation nobody will fill leaves no empty body.
                        if let Slot::New(file) = slot {
                            file.abandon();
                        }
                        return Err(reason);
                    }
                    session.receive(slot, &binding, &mut reader, writer).await?
                }
                Err(reason) => Response::refused(&reason),
            },
            Request::ReadSlot { binding, offset } => session.read_slot(&binding, offset),
            Request::ReadReceipt { receipt, offset } => session.read_receipt(&receipt, offset),
            _ => return Err(Closed::Session),
        };
        send(writer, &response, deadline).await?;
    }
    Ok(())
}

/// One frame, bounded by the session deadline in socket mode: a producer
/// that stops reading cannot hold the session past it.
async fn send<W: AsyncWrite + Unpin>(
    writer: &mut W,
    response: &Response,
    deadline: Option<Instant>,
) -> Result<(), Closed> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, write_frame(writer, response))
            .await
            .map_err(|_| Closed::Session)?,
        None => write_frame(writer, response).await,
    }
}

/// The next frame within IDLE and, in socket mode, before the deadline.
async fn next(
    reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    deadline: Option<Instant>,
) -> Result<Option<Request>, Closed> {
    let idle = Instant::now() + IDLE;
    let until = deadline.map_or(idle, |deadline| deadline.min(idle));
    tokio::time::timeout_at(until, read_frame(reader, MAX_REQUEST_BYTES))
        .await
        .map_err(|_| Closed::Session)?
}

struct Session<'a> {
    expected: Expected,
    store: &'a SeedStore,
    body: Option<BodyReader>,
    certified: Option<super::certified::Reserved>,
    deadline: Option<Instant>,
}

// These artifacts only cross the dedicated, PID-bound transports.
fn dedicated(kind: ArtifactKind) -> bool {
    matches!(
        kind,
        ArtifactKind::SeedVerification | ArtifactKind::SeedGapActuals
    )
}

impl Session<'_> {
    fn reserve(&mut self, binding: &Binding) -> Result<Slot, Closed> {
        binding.validate()?;
        if !self.expected.writes(binding) || dedicated(binding.kind) {
            return Err(Closed::Provenance);
        }
        if let Some(reserved) = &mut self.certified {
            return reserved.take(binding);
        }
        self.store.begin(binding)
    }

    /// Records until `End`. A refused record ends the whole session: the
    /// producer may still be writing, and only closing the socket stops it.
    async fn receive<W: AsyncWrite + Unpin>(
        &mut self,
        slot: Slot,
        binding: &Binding,
        reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
        writer: &mut W,
    ) -> Result<Response, Closed> {
        let mut slot = slot;
        let mut first = true;
        loop {
            let request = match next(reader, self.deadline).await {
                Ok(request) => request,
                Err(reason) => {
                    // A lost or timed-out producer leaves no temporary body.
                    if let Slot::New(file) = slot {
                        file.abandon();
                    }
                    return Err(reason);
                }
            };
            let added = match request {
                Some(Request::Record { record }) => {
                    let allowed = super::certified::check_record(
                        self.certified.as_ref(),
                        binding,
                        &record,
                        first,
                    );
                    first = false;
                    allowed.and_then(|()| match &mut slot {
                        Slot::New(file) => file.add(&record),
                        Slot::Existing(_, digest) => digest.add(&record),
                    })
                }
                Some(Request::End { .. }) if first && self.certified.is_some() => {
                    Err(Closed::Partial)
                }
                Some(Request::End { cursor }) => {
                    return Ok(match finish(slot, binding, cursor) {
                        Ok(receipt) => Response::Receipt { receipt },
                        Err(reason) => Response::refused(&reason),
                    });
                }
                Some(Request::Abort) => {
                    if let Slot::New(file) = slot {
                        file.abandon();
                    }
                    return Ok(Response::refused(&Closed::Partial));
                }
                _ => Err(Closed::Session),
            };
            if let Err(reason) = added {
                if let Slot::New(file) = slot {
                    file.abandon();
                }
                send(writer, &Response::refused(&reason), self.deadline).await?;
                return Err(reason);
            }
        }
    }

    fn read_slot(&mut self, binding: &Binding, offset: u64) -> Response {
        if !self.expected.writes(binding) || dedicated(binding.kind) {
            return Response::refused(&Closed::Provenance);
        }
        let dataset = binding.target.dataset_id;
        match self.store.find(dataset, binding.operation_id, binding.kind) {
            Ok(None) => Response::Absent,
            Ok(Some(receipt)) if receipt.envelope.binding != *binding => {
                Response::refused(&Closed::Conflict)
            }
            Ok(Some(receipt)) => self.read_receipt(&receipt, offset),
            Err(reason) => Response::refused(&reason),
        }
    }

    /// Any operation of this dataset may be read by its exact receipt (the
    /// previous seed's input is provenance of this one); never written.
    fn read_receipt(&mut self, receipt: &Receipt, offset: u64) -> Response {
        if receipt.envelope.binding.target.dataset_id != self.expected.dataset_id
            || dedicated(receipt.envelope.binding.kind)
        {
            return Response::refused(&Closed::Provenance);
        }
        match self.page(receipt, offset) {
            Ok(response) => response,
            Err(reason) => {
                self.body = None;
                Response::refused(&reason)
            }
        }
    }

    fn page(&mut self, receipt: &Receipt, offset: u64) -> Result<Response, Closed> {
        let reusable = self
            .body
            .as_ref()
            .is_some_and(|body| body.receipt == *receipt && body.offset == offset);
        if !reusable {
            let mut body = self.store.open_body(receipt)?;
            body.skip_to(offset)?;
            self.body = Some(body);
        }
        let body = self.body.as_mut().ok_or(Closed::Partial)?;
        let (records, complete) = body.page()?;
        Ok(Response::Page {
            receipt: body.receipt.clone(),
            records,
            next_offset: body.offset,
            complete,
        })
    }
}

fn finish(
    slot: Slot,
    binding: &Binding,
    cursor: super::super::types::Cursor,
) -> Result<Receipt, Closed> {
    cursor.validate()?;
    match slot {
        Slot::New(file) => file.publish(cursor),
        Slot::Existing(receipt, digest) => {
            if digest.envelope(binding.clone(), cursor) != receipt.envelope {
                return Err(Closed::Conflict);
            }
            Ok(receipt)
        }
    }
}

/// `<operation_id> <dataset_id> <activation_id> <producer_pid>`, canonical.
fn parse_argv(arguments: &[String]) -> Option<(Uuid, Uuid, Uuid, i32)> {
    let [operation, dataset, activation, pid_text] = arguments else {
        return None;
    };
    let uuid = |text: &String| {
        Uuid::parse_str(text)
            .ok()
            .filter(|id| !id.is_nil() && id.hyphenated().to_string() == *text)
    };
    let pid = pid_text
        .parse::<i32>()
        .ok()
        .filter(|pid| *pid > 0 && pid.to_string() == *pid_text)?;
    Some((uuid(operation)?, uuid(dataset)?, uuid(activation)?, pid))
}

/// The actor runs under its own service UID, never the producer's. A
/// `test-hooks` build may share it when the launcher says so explicitly.
fn distinct_uid(config: &SinkConfig, euid: u32) -> Result<(), &'static str> {
    if config.producer_uid != euid {
        return Ok(());
    }
    #[cfg(feature = "test-hooks")]
    if std::env::var(TEST_SAME_UID_ENV).as_deref() == Ok("1") {
        eprintln!("seed_sink_same_uid_unverified");
        return Ok(());
    }
    Err("same_uid")
}

/// Entry point of the binary. stderr holds only a closed code.
pub fn main_entry() -> i32 {
    match run() {
        Ok(()) => 0,
        Err((code, exit)) => {
            eprintln!("{{\"event\":\"seed_sink_refused\",\"code\":\"{code}\"}}");
            exit
        }
    }
}

fn run() -> Result<(), (&'static str, i32)> {
    let arguments = crate::actor_socket::arguments();
    let euid = rustix::process::geteuid().as_raw();
    if let Some(slot) = arguments.as_deref().and_then(|arguments| {
        crate::actor_socket::config_argument(arguments, crate::actor_socket::SEED_SINK_ACTOR)
    }) {
        return run_socket(slot, euid);
    }
    let (operation_id, dataset_id, activation_id, producer_pid) = arguments
        .as_deref()
        .and_then(parse_argv)
        .ok_or(("usage", 2))?;
    let config = load(&config_path(), euid).map_err(|error| (error.0, 3))?;
    distinct_uid(&config, euid).map_err(|code| (code, 3))?;
    let store = SeedStore::open(&config, euid).map_err(|_| ("root", 3))?;
    let socket = crate::actor_socket::stdin_socket().map_err(|code| (code, 4))?;
    let expected = Expected {
        operation_id,
        dataset_id,
        activation_id,
        producer_pid,
        producer_uid: config.producer_uid,
    };
    runtime()?.block_on(async {
        let stream = UnixStream::from_std(socket).map_err(|_| ("socket", 4))?;
        serve(stream, expected, &store)
            .await
            .map_err(|reason| (closed_code(&reason), 5))
    })
}

/// `--config /etc/metrilark/slot_<x>/seed-sink.conf` from the socket unit.
fn run_socket(
    slot: crate::journal_readback::NodeSlot,
    euid: u32,
) -> Result<(), (&'static str, i32)> {
    let config = load(&slot_config_path(slot), euid).map_err(|error| (error.0, 3))?;
    distinct_uid(&config, euid).map_err(|code| (code, 3))?;
    let worker = crate::actor_socket::expected_peer_uid().map_err(|code| (code, 3))?;
    socket_producer(&config, worker).map_err(|code| (code, 3))?;
    let store = SeedStore::open(&config, euid).map_err(|_| ("root", 3))?;
    let socket = crate::actor_socket::stdin_socket().map_err(|code| (code, 4))?;
    runtime()?.block_on(async {
        let stream = UnixStream::from_std(socket).map_err(|_| ("socket", 4))?;
        match serve_socket(stream, config.producer_uid, &store, SESSION_LIMIT).await {
            Ok(()) => Ok(()),
            Err(SessionEnd::Deadline) => Err((SESSION_DEADLINE, 5)),
            Err(SessionEnd::Closed(reason)) => Err((closed_code(&reason), 5)),
        }
    })
}

/// Behind the socket unit the only producer is the worker (4-08 S19a
/// review F3): a slot config naming another uid would let that uid's
/// containers write seed artifacts, so it is refused, as the readback
/// actor accepts only `WORKER_UID`.
pub(super) fn socket_producer(config: &SinkConfig, worker_uid: u32) -> Result<(), &'static str> {
    if config.producer_uid == worker_uid {
        Ok(())
    } else {
        Err("producer_uid_not_worker")
    }
}

/// The unit's slot path; a `test-hooks` build may redirect it, as for the
/// spawned actor (`config_path`).
fn slot_config_path(slot: crate::journal_readback::NodeSlot) -> std::path::PathBuf {
    #[cfg(feature = "test-hooks")]
    if let Some(path) = std::env::var_os(super::config::TEST_CONFIG_ENV) {
        return std::path::PathBuf::from(path);
    }
    std::path::PathBuf::from(crate::actor_socket::slot_config_path(
        crate::actor_socket::SEED_SINK_ACTOR,
        slot,
    ))
}

fn runtime() -> Result<tokio::runtime::Runtime, (&'static str, i32)> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| ("runtime", 5))
}

fn closed_code(reason: &Closed) -> &'static str {
    match reason {
        Closed::Session => "seed_session",
        Closed::Cap => "seed_cap",
        Closed::Envelope => "seed_envelope",
        _ => "seed_refused",
    }
}
