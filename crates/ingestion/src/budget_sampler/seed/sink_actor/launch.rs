//! One local, supervised recovery invocation. These are accepted sockets,
//! never a socketpair inherited from a parent (which would identify the
//! creator instead of the service). The root launcher checks its actor
//! child before starting producers. Only it can supply the child PIDs.
//! The actor independently checks service accounts and real socket peers.
//! No path, executable, login or free-form argument crosses this link.
use super::super::{ArtifactKind, Binding, Closed};
use super::{
    Expected, SeedStore,
    verification::{Producers, Roles, pin},
    wire::write_frame,
};
use serde::{Deserialize, Serialize};
use std::process::Child;
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    time::timeout,
};

#[path = "launch_service.rs"]
mod service;
pub use service::{Channel, Service};

#[path = "launch_supervisor.rs"]
mod supervisor;
pub use supervisor::{Plan, Program, Supervisor};

#[path = "launch_direct.rs"]
mod direct;
pub use direct::{Direct, die_with_parent};

#[cfg(test)]
#[path = "launch_tests.rs"]
mod tests;

const HANDSHAKE: Duration = Duration::from_secs(30);
const FRAME: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Source,
    Confirm,
    Gap,
    Verify,
}

impl Phase {
    fn kind(self) -> ArtifactKind {
        match self {
            Self::Source | Self::Confirm => ArtifactKind::SeedSource,
            Self::Gap => ArtifactKind::SeedGapActuals,
            Self::Verify => ArtifactKind::SeedVerification,
        }
    }
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    binding: Binding,
    phase: Phase,
}

impl Request {
    fn new(binding: &Binding, phase: Phase) -> Result<Self, Closed> {
        binding.validate()?;
        if binding.kind != phase.kind() {
            return Err(Closed::Scope);
        }
        Ok(Self {
            binding: binding.clone(),
            phase,
        })
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "roles", rename_all = "snake_case", deny_unknown_fields)]
enum Pids {
    Pair { worker: i32, journal: i32 },
    Worker { worker: i32 },
    Journal { journal: i32 },
}

impl Pids {
    fn validate(self, phase: Phase, actor: i32, supervisor: i32) -> Result<(), Closed> {
        let valid = |pid| pid > 0 && pid != actor && pid != supervisor;
        match (phase, self) {
            (Phase::Source | Phase::Verify, Self::Pair { worker, journal })
                if valid(worker) && valid(journal) && worker != journal =>
            {
                Ok(())
            }
            (Phase::Confirm, Self::Journal { journal }) if valid(journal) => Ok(()),
            (Phase::Gap, Self::Worker { worker }) if valid(worker) => Ok(()),
            _ => Err(Closed::Session),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    request: Request,
    pids: Pids,
}

async fn send(stream: &mut UnixStream, message: &impl Serialize) -> Result<(), Closed> {
    write_frame(stream, message).await?;
    stream.shutdown().await.map_err(|_| Closed::Session)
}

async fn single<T: Serialize + for<'de> Deserialize<'de>>(
    stream: &mut UnixStream,
) -> Result<T, Closed> {
    let mut bytes = Vec::new();
    stream
        .take(FRAME as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Closed::Session)?;
    if bytes.len() > FRAME {
        return Err(Closed::Cap);
    }
    if bytes.pop() != Some(b'\n') {
        return Err(Closed::Session);
    }
    let frame: T = serde_json::from_slice(&bytes).map_err(|_| Closed::Envelope)?;
    if serde_json::to_vec(&frame).map_err(|_| Closed::Envelope)? != bytes {
        return Err(Closed::Envelope);
    }
    Ok(frame)
}

/// The next connection from a peer that `wanted` accepts by its kernel
/// credentials (pid, uid). A name only finds a socket, so any local process
/// may connect first: such a connection is dropped and the wait goes on,
/// bounded by the caller's handshake deadline (review of the recovery
/// channel, item 6), instead of ending the whole session.
async fn accept_from(
    listener: &UnixListener,
    mut wanted: impl FnMut(Option<i32>, u32) -> bool,
) -> Result<UnixStream, Closed> {
    loop {
        let (socket, _) = listener.accept().await.map_err(|_| Closed::Session)?;
        if let Ok(peer) = socket.peer_cred()
            && wanted(peer.pid(), peer.uid())
        {
            return Ok(socket);
        }
    }
}

fn child_pid(child: &mut Child) -> Result<i32, Closed> {
    if child.try_wait().map_err(|_| Closed::Session)?.is_some() {
        return Err(Closed::Session);
    }
    i32::try_from(child.id()).map_err(|_| Closed::Session)
}

fn pid() -> i32 {
    rustix::process::getpid().as_raw_nonzero().get()
}

fn parent(control: &UnixStream) -> Result<i32, Closed> {
    let peer = control.peer_cred().map_err(|_| Closed::Session)?;
    let supervisor = rustix::process::getppid()
        .ok_or(Closed::Session)?
        .as_raw_nonzero()
        .get();
    if rustix::process::geteuid().is_root() || peer.uid() != 0 || peer.pid() != Some(supervisor) {
        return Err(Closed::Session);
    }
    Ok(supervisor)
}

/// Root supervisor half. Retain the child handles until the actor exits.
/// The surrounding service owns the executable allowlist and process cleanup.
pub struct Authorized<'a> {
    control: UnixStream,
    actor: &'a mut Child,
    journal_uid: u32,
    worker: Option<i32>,
    journal: Option<i32>,
    usable: bool,
    request: Request,
}

impl std::fmt::Debug for Authorized<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Authorized").finish_non_exhaustive()
    }
}

impl<'a> Authorized<'a> {
    /// The expected invocation is fixed by the supervisor independently of
    /// what the actor asks for. Start the corresponding children only on Ok.
    pub async fn accept(
        mut control: UnixStream,
        actor: &'a mut Child,
        actor_uid: u32,
        journal_uid: u32,
        binding: &Binding,
        phase: Phase,
    ) -> Result<Self, Closed> {
        let request = Request::new(binding, phase)?;
        let peer = control.peer_cred().map_err(|_| Closed::Session)?;
        if !rustix::process::geteuid().is_root()
            || matches!(actor_uid, 0 | u32::MAX)
            || actor_uid == crate::actor_socket::WORKER_UID
            || matches!(journal_uid, 0 | u32::MAX | crate::actor_socket::WORKER_UID)
            || journal_uid == actor_uid
            || peer.uid() != actor_uid
            || peer.pid() != Some(child_pid(actor)?)
        {
            return Err(Closed::Session);
        }
        let received: Request = timeout(HANDSHAKE, single(&mut control))
            .await
            .map_err(|_| Closed::Session)??;
        if received != request {
            return Err(Closed::Conflict);
        }
        Ok(Self {
            control,
            actor,
            journal_uid,
            worker: None,
            journal: None,
            usable: true,
            request,
        })
    }

    /// The exact role set is checked a second time on the receiving side.
    pub async fn handoff(
        mut self,
        worker: Option<&mut Child>,
        journal: Option<&mut Child>,
    ) -> Result<(), Closed> {
        let worker = worker.map(child_pid).transpose()?;
        let journal = journal.map(child_pid).transpose()?;
        if !self.usable || worker != self.worker || journal != self.journal {
            return Err(Closed::Session);
        }
        let pids = match (worker, journal) {
            (Some(worker), Some(journal)) => Pids::Pair { worker, journal },
            (Some(worker), None) => Pids::Worker { worker },
            (None, Some(journal)) => Pids::Journal { journal },
            _ => return Err(Closed::Session),
        };
        pids.validate(self.request.phase, child_pid(self.actor)?, pid())?;
        let grant = Grant {
            request: self.request,
            pids,
        };
        timeout(HANDSHAKE, send(&mut self.control, &grant))
            .await
            .map_err(|_| Closed::Session)?
    }
}

pub type Peer = (Expected, UnixStream);

/// The private actor connects to the root listener. A separate, fresh
/// service listener is used per invocation and closes on refusal or timeout.
pub struct Activation {
    control: UnixStream,
    listener: UnixListener,
    supervisor: i32,
    roles: Roles,
}

impl std::fmt::Debug for Activation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Activation").finish_non_exhaustive()
    }
}

impl Activation {
    pub fn new(
        store: &SeedStore,
        control: UnixStream,
        listener: UnixListener,
    ) -> Result<Self, Closed> {
        let roles = store.recovery_roles()?;
        let supervisor = parent(&control)?;
        Ok(Self {
            control,
            listener,
            supervisor,
            roles,
        })
    }

    async fn start(&mut self, b: &Binding, phase: Phase) -> Result<Pids, Closed> {
        let request = Request::new(b, phase)?;
        send(&mut self.control, &request).await?;
        let grant: Grant = single(&mut self.control).await?;
        if grant.request != request {
            return Err(Closed::Conflict);
        }
        grant.pids.validate(phase, pid(), self.supervisor)?;
        Ok(grant.pids)
    }

    /// The next connection of one of `pids`; any other peer is dropped.
    async fn next(&self, pids: &[i32]) -> Result<UnixStream, Closed> {
        accept_from(&self.listener, |pid, _| {
            pid.is_some_and(|pid| pids.contains(&pid))
        })
        .await
    }

    fn authenticate(
        socket: UnixStream,
        b: &Binding,
        producer_pid: i32,
        producer_uid: u32,
    ) -> Result<Peer, Closed> {
        let peer = (
            Expected {
                operation_id: b.operation_id,
                dataset_id: b.target.dataset_id,
                activation_id: b.target.activation_id,
                producer_pid,
                producer_uid,
            },
            socket,
        );
        pin(&peer, b, producer_uid)?;
        Ok(peer)
    }

    /// Either connection may arrive first. Never send a challenge to one
    /// producer before authenticating the other.
    pub async fn pair(mut self, binding: &Binding) -> Result<Producers, Closed> {
        let phase = match binding.kind {
            ArtifactKind::SeedSource => Phase::Source,
            ArtifactKind::SeedVerification => Phase::Verify,
            _ => return Err(Closed::Scope),
        };
        timeout(HANDSHAKE, async {
            let Pids::Pair { worker, journal } = self.start(binding, phase).await? else {
                return Err(Closed::Session);
            };
            let first = self.next(&[worker, journal]).await?;
            let first_pid = first.peer_cred().map_err(|_| Closed::Session)?.pid();
            let (w, j) = if first_pid == Some(worker) {
                (first, self.next(&[journal]).await?)
            } else if first_pid == Some(journal) {
                (self.next(&[worker]).await?, first)
            } else {
                return Err(Closed::Session);
            };
            Ok(Producers {
                worker: Self::authenticate(w, binding, worker, self.roles.worker)?,
                journal: Self::authenticate(j, binding, journal, self.roles.journal)?,
            })
        })
        .await
        .map_err(|_| Closed::Session)?
    }

    pub async fn single(mut self, binding: &Binding) -> Result<Peer, Closed> {
        let phase = match binding.kind {
            ArtifactKind::SeedSource => Phase::Confirm,
            ArtifactKind::SeedGapActuals => Phase::Gap,
            _ => return Err(Closed::Scope),
        };
        timeout(HANDSHAKE, async {
            let (id, uid) = match self.start(binding, phase).await? {
                Pids::Worker { worker } => (worker, self.roles.worker),
                Pids::Journal { journal } => (journal, self.roles.journal),
                _ => return Err(Closed::Session),
            };
            Self::authenticate(self.next(&[id]).await?, binding, id, uid)
        })
        .await
        .map_err(|_| Closed::Session)?
    }
}
