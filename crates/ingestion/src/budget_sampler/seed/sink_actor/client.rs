//! The producer side: starts the actor and speaks to it over a socket pair.
use super::super::stream::{
    DigestState, ReadRequest, Readback, SeedSink, SeedStream, authority::Sealed,
};
use super::super::types::{Binding, Closed, Origin, Receipt};
use super::wire::{
    MAX_RESPONSE_BYTES, Request, Response, closed_from_code, read_frame, write_frame,
};
use std::os::fd::OwnedFd;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use uuid::Uuid;

/// How long the actor may take to exit once the producer closes its end.
const EXIT_WAIT: Duration = Duration::from_secs(30);

/// Which actor program runs. Production has one fixed path; elevation to
/// the actor UID is deployment state (the root-owned launcher).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launcher {
    Installed,
    /// A `test-hooks` build only: a built actor with its own config file.
    /// `same_uid` lets it run under the producer's UID (CI, macOS); the
    /// distinct service UID is proven only on the stand.
    #[cfg(feature = "test-hooks")]
    Program {
        program: std::path::PathBuf,
        config: std::path::PathBuf,
        same_uid: bool,
    },
}

/// [`SeedSink`] backed by one actor invocation bound to one operation.
#[derive(Debug)]
pub struct ActorSink {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
    child: Option<tokio::process::Child>,
}

impl ActorSink {
    /// Starts the actor for `operation_id` and `target`, with this process
    /// as the only peer it accepts, and passes the operation challenge.
    pub async fn spawn(
        launcher: &Launcher,
        operation_id: Uuid,
        target: Origin,
    ) -> Result<Self, Closed> {
        let (mine, theirs) = std::os::unix::net::UnixStream::pair().map_err(|_| Closed::Session)?;
        let mut command = match launcher {
            Launcher::Installed => tokio::process::Command::new(super::ACTOR_PROGRAM),
            #[cfg(feature = "test-hooks")]
            Launcher::Program { program, .. } => tokio::process::Command::new(program),
        };
        command
            .arg(operation_id.hyphenated().to_string())
            .arg(target.dataset_id.hyphenated().to_string())
            .arg(target.activation_id.hyphenated().to_string())
            .arg(std::process::id().to_string())
            .env_clear()
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        #[cfg(feature = "test-hooks")]
        if let Launcher::Program {
            config, same_uid, ..
        } = launcher
        {
            command.env(super::config::TEST_CONFIG_ENV, config);
            if *same_uid {
                command.env(super::server::TEST_SAME_UID_ENV, "1");
            }
        }
        let child = command.spawn().map_err(|_| Closed::Session)?;
        mine.set_nonblocking(true).map_err(|_| Closed::Session)?;
        let stream = UnixStream::from_std(mine).map_err(|_| Closed::Session)?;
        Self::connect(stream, Some(child), operation_id, target).await
    }

    /// Connects to the slot's socket unit (4-08 S19a): `directory` holds
    /// `seed-sink-<a|b>.sock` (`actor_socket::ACTOR_SOCKETS` in the worker).
    /// The unit starts the actor; the peer uid and the `Hello` bind it.
    pub async fn connect_socket(
        directory: &str,
        slot: crate::journal_readback::NodeSlot,
        operation_id: Uuid,
        target: Origin,
    ) -> Result<Self, Closed> {
        let path =
            crate::actor_socket::socket_path(directory, crate::actor_socket::SEED_SINK_ACTOR, slot);
        let stream = UnixStream::connect(path)
            .await
            .map_err(|_| Closed::Session)?;
        Self::connect(stream, None, operation_id, target).await
    }

    pub(super) async fn connect(
        stream: UnixStream,
        child: Option<tokio::process::Child>,
        operation_id: Uuid,
        target: Origin,
    ) -> Result<Self, Closed> {
        let (reader, writer) = stream.into_split();
        let mut sink = Self {
            reader: BufReader::new(reader),
            writer,
            child,
        };
        let hello = Request::Hello {
            operation_id,
            dataset_id: target.dataset_id,
            activation_id: target.activation_id,
        };
        match sink.call(&hello).await? {
            Response::Ready => Ok(sink),
            other => Err(refusal(other)),
        }
    }

    /// Ends the session; the actor must exit cleanly.
    pub async fn finish(mut self) -> Result<(), Closed> {
        self.writer.shutdown().await.map_err(|_| Closed::Session)?;
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        let status = tokio::time::timeout(EXIT_WAIT, child.wait())
            .await
            .map_err(|_| Closed::Session)?
            .map_err(|_| Closed::Session)?;
        if status.success() {
            Ok(())
        } else {
            Err(Closed::Session)
        }
    }

    async fn send(&mut self, request: &Request) -> Result<(), Closed> {
        if write_frame(&mut self.writer, request).await.is_ok() {
            return Ok(());
        }
        // The actor ends the session after a refused record: its last frame
        // carries the reason.
        Err(self.receive().await.map_or_else(|reason| reason, refusal))
    }

    async fn receive(&mut self) -> Result<Response, Closed> {
        read_frame(&mut self.reader, MAX_RESPONSE_BYTES)
            .await?
            .ok_or(Closed::Session)
    }

    async fn call(&mut self, request: &Request) -> Result<Response, Closed> {
        self.send(request).await?;
        self.receive().await
    }

    /// The producer's own stream failed: the reservation stays partial.
    async fn abort(&mut self, reason: Closed) -> Closed {
        match self.call(&Request::Abort).await {
            Ok(Response::Refused { .. }) => reason,
            Ok(_) => Closed::Session,
            Err(failure) => failure,
        }
    }

    async fn stream_records(
        &mut self,
        stream: &mut (impl SeedStream + Send),
        digest: &mut DigestState,
    ) -> Result<(), Closed> {
        loop {
            let record = match stream.next().await {
                Ok(Some(record)) => record,
                Ok(None) => return Ok(()),
                Err(reason) => return Err(self.abort(reason).await),
            };
            if let Err(reason) = digest.add(&record) {
                return Err(self.abort(reason).await);
            }
            self.send(&Request::Record {
                record: Box::new(record),
            })
            .await?;
        }
    }
}

fn refusal(response: Response) -> Closed {
    match response {
        Response::Refused { code } => closed_from_code(&code),
        _ => Closed::Session,
    }
}

impl Sealed for ActorSink {}

impl SeedSink for ActorSink {
    async fn put(
        &mut self,
        binding: &Binding,
        stream: &mut (impl SeedStream + Send),
    ) -> Result<Receipt, Closed> {
        binding.validate()?;
        let put = Request::Put {
            binding: binding.clone(),
        };
        match self.call(&put).await? {
            Response::Ready => {}
            other => return Err(refusal(other)),
        }
        let mut digest = DigestState::default();
        self.stream_records(stream, &mut digest).await?;
        let cursor = match stream
            .cursor()
            .and_then(|cursor| cursor.validate().map(|()| cursor))
        {
            Ok(cursor) => cursor,
            Err(reason) => return Err(self.abort(reason).await),
        };
        match self.call(&Request::End { cursor }).await? {
            Response::Receipt { receipt }
                if !receipt.receipt_id.is_nil()
                    && receipt.envelope == digest.envelope(binding.clone(), cursor) =>
            {
                Ok(receipt)
            }
            Response::Receipt { .. } => Err(Closed::Envelope),
            other => Err(refusal(other)),
        }
    }

    async fn readback(
        &mut self,
        request: &ReadRequest,
        offset: u64,
    ) -> Result<Option<Readback>, Closed> {
        let frame = match request {
            ReadRequest::Slot(binding) => Request::ReadSlot {
                binding: binding.clone(),
                offset,
            },
            ReadRequest::Receipt(receipt) => Request::ReadReceipt {
                receipt: Box::new(receipt.clone()),
                offset,
            },
        };
        match self.call(&frame).await? {
            Response::Absent => Ok(None),
            Response::Page {
                receipt,
                records,
                next_offset,
                complete,
            } => Ok(Some(Readback {
                receipt,
                records,
                next_offset,
                complete,
            })),
            other => Err(refusal(other)),
        }
    }
}
