//! Linux foreground launch in a shared PID and network namespace. A name
//! only finds a socket. Trust comes from the kernel peer and child checks,
//! never from knowing the name. No file is created, unlinked or inherited.
use super::{
    Activation, Channel, Closed, HANDSHAKE, Phase, Program, SeedStore, Supervisor, UnixListener,
    UnixStream, pid, timeout,
};
use std::process::Child;

enum Endpoint {
    Actor,
    Service,
    Data(Phase),
}

impl Endpoint {
    fn address(&self, supervisor: i32) -> String {
        let purpose = match self {
            Self::Actor => "actor",
            Self::Service => "service",
            Self::Data(Phase::Source) => "source",
            Self::Data(Phase::Confirm) => "confirm",
            Self::Data(Phase::Verify) => "verify",
            Self::Data(Phase::Gap) => "gap",
        };
        format!("\0metrilark-recovery-v1.{supervisor}.{purpose}")
    }
    fn listen(&self, supervisor: i32) -> Result<UnixListener, Closed> {
        UnixListener::bind(self.address(supervisor)).map_err(|_| Closed::Session)
    }
    async fn connect(&self, supervisor: i32) -> Result<UnixStream, Closed> {
        timeout(HANDSHAKE, UnixStream::connect(self.address(supervisor)))
            .await
            .map_err(|_| Closed::Session)?
            .map_err(|_| Closed::Session)
    }
}

/// Ties a foreground child to its root launcher (review of the recovery
/// channel, item 2): when the launcher dies, even by SIGKILL, the kernel
/// kills this child instead of leaving it to write on. The workspace
/// forbids `unsafe`, so this runs first in the child instead of in
/// `pre_exec`; every caller then compares `getppid` with the parent it
/// authenticates, which refuses a child whose launcher died before the
/// signal was set. Linux sends the signal when the launcher's spawning
/// thread exits: the launchers spawn from their runtime's own threads.
pub fn die_with_parent() -> Result<(), Closed> {
    #[cfg(target_os = "linux")]
    rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL))
        .map_err(|_| Closed::Session)?;
    Ok(())
}

fn supervisor_pid() -> Result<i32, Closed> {
    if !cfg!(target_os = "linux") || rustix::process::geteuid().is_root() {
        return Err(Closed::Session);
    }
    die_with_parent()?;
    Ok(rustix::process::getppid()
        .ok_or(Closed::Session)?
        .as_raw_nonzero()
        .get())
}

/// Bind both root endpoints before spawning any service. Only one
/// invocation per supervisor is possible at a time.
pub struct Direct {
    actors: UnixListener,
    services: UnixListener,
}

impl std::fmt::Debug for Direct {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Direct").finish_non_exhaustive()
    }
}

impl Direct {
    pub fn listen() -> Result<Self, Closed> {
        if !cfg!(target_os = "linux") || !rustix::process::geteuid().is_root() {
            return Err(Closed::Session);
        }
        Ok(Self {
            actors: Endpoint::Actor.listen(pid())?,
            services: Endpoint::Service.listen(pid())?,
        })
    }

    pub fn supervise(self, actor: Child, actor_uid: u32, journal_uid: u32) -> Supervisor {
        Supervisor::new(actor, actor_uid, journal_uid, self.actors, self.services)
    }
}

impl Activation {
    /// The actor creates its private data listener first. For a new source
    /// open Source then Confirm, in that order. A replay opens only Confirm.
    pub async fn direct(store: &SeedStore, phase: Phase) -> Result<Self, Closed> {
        let parent = supervisor_pid()?;
        store.recovery_roles()?;
        let data = Endpoint::Data(phase).listen(parent)?;
        let control = Endpoint::Actor.connect(parent).await?;
        Self::new(store, control, data)
    }
}

impl Channel {
    /// A producer uses no path or socket descriptor supplied by a caller.
    pub async fn direct(program: Program) -> Result<Self, Closed> {
        let parent = supervisor_pid()?;
        let data = Endpoint::Data(program.phase()).connect(parent).await?;
        let control = Endpoint::Service.connect(parent).await?;
        let channel = Self::receive(control, data).await?;
        channel.check_program(program)?;
        Ok(channel)
    }
}
