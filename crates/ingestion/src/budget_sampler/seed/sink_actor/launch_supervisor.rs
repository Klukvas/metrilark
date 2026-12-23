//! One direct, supervised actor invocation. The two control listeners are
//! fresh and disjoint: the actor may already have connected for its second
//! phase while the first pair is being admitted. Only the actor sees the
//! data sockets. Keep even exited producers unreaped until the actor exits.
use super::{
    Authorized, Binding, Closed, HANDSHAKE, Phase, Request, Service, UnixListener, UnixStream,
};
use std::process::Child;
use std::time::Duration;
use tokio::time::{sleep, timeout};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    BeforeArchive,
    ConfirmOnly,
    Gap,
    Verify,
}

impl Plan {
    /// Validate the complete invocation before creating any child process.
    pub fn check(self, binding: &Binding) -> Result<(), Closed> {
        for &phase in self.phases() {
            Request::new(binding, phase)?;
        }
        Ok(())
    }

    pub fn programs(self) -> impl Iterator<Item = Program> {
        self.phases()
            .iter()
            .flat_map(|phase| phase.programs())
            .copied()
    }

    fn phases(self) -> &'static [Phase] {
        match self {
            Self::BeforeArchive => &[Phase::Source, Phase::Confirm],
            Self::ConfirmOnly => &[Phase::Confirm],
            Self::Gap => &[Phase::Gap],
            Self::Verify => &[Phase::Verify],
        }
    }
}

/// The installation maps these to fixed service entry points. No paths,
/// environment, command arguments or accounts come from a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Program {
    WorkerSeal,
    JournalHold,
    JournalConfirm,
    WorkerActuals,
    WorkerHours,
    JournalHours,
}

impl Program {
    pub fn phase(self) -> Phase {
        match self {
            Self::WorkerSeal | Self::JournalHold => Phase::Source,
            Self::JournalConfirm => Phase::Confirm,
            Self::WorkerActuals => Phase::Gap,
            Self::WorkerHours | Self::JournalHours => Phase::Verify,
        }
    }

    pub fn service(self) -> Service {
        match self {
            Self::WorkerSeal | Self::WorkerActuals | Self::WorkerHours => Service::Worker,
            Self::JournalHold | Self::JournalConfirm | Self::JournalHours => Service::Journal,
        }
    }
}

impl Phase {
    fn programs(self) -> &'static [Program] {
        match self {
            Self::Source => &[Program::WorkerSeal, Program::JournalHold],
            Self::Confirm => &[Program::JournalConfirm],
            Self::Gap => &[Program::WorkerActuals],
            Self::Verify => &[Program::WorkerHours, Program::JournalHours],
        }
    }
}

/// A producer must run in the foreground without descendants. The launcher
/// owns the actor from construction, including cancellation before first poll.
pub struct Supervisor {
    actor: Child,
    actor_uid: u32,
    journal_uid: u32,
    actors: UnixListener,
    producers: UnixListener,
    children: Vec<Child>,
}

impl std::fmt::Debug for Supervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Supervisor").finish_non_exhaustive()
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        for child in std::iter::once(&mut self.actor).chain(&mut self.children) {
            // Child remembers a reaped status and won't signal a recycled PID.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The connection of the child `pid` (and `uid`, when given); connections
/// of any other local process are dropped until the handshake deadline.
async fn accept(listener: &UnixListener, pid: i32, uid: Option<u32>) -> Result<UnixStream, Closed> {
    timeout(
        HANDSHAKE,
        super::accept_from(listener, |peer_pid, peer_uid| {
            peer_pid == Some(pid) && uid.is_none_or(|uid| uid == peer_uid)
        }),
    )
    .await
    .map_err(|_| Closed::Session)?
}

async fn success(child: &mut Child) -> Result<(), Closed> {
    loop {
        if let Some(status) = child.try_wait().map_err(|_| Closed::Session)? {
            return if status.success() {
                Ok(())
            } else {
                Err(Closed::Session)
            };
        }
        sleep(Duration::from_millis(25)).await;
    }
}

impl Supervisor {
    /// A replay that completed from local files must not launch any
    /// services. The same cancellation and exit checks still apply.
    pub async fn read_only(mut self) -> Result<(), Closed> {
        timeout(
            super::super::server::SESSION_LIMIT,
            success(&mut self.actor),
        )
        .await
        .map_err(|_| Closed::Session)?
    }

    pub fn new(
        actor: Child,
        actor_uid: u32,
        journal_uid: u32,
        actors: UnixListener,
        producers: UnixListener,
    ) -> Self {
        Self {
            actor,
            actor_uid,
            journal_uid,
            actors,
            producers,
            children: Vec::with_capacity(3),
        }
    }

    /// The caller selects the plan from trusted operation state before the
    /// actor connects. A source replay uses ConfirmOnly. Complete gap and
    /// verification replays read their local receipts without this launcher.
    pub async fn run(
        mut self,
        binding: &Binding,
        plan: Plan,
        mut start: impl FnMut(Program) -> Result<Child, Closed>,
    ) -> Result<(), Closed> {
        timeout(super::super::server::SESSION_LIMIT, async {
            plan.check(binding)?;
            for &phase in plan.phases() {
                let actor = super::child_pid(&mut self.actor)?;
                let control = accept(&self.actors, actor, Some(self.actor_uid)).await?;
                if matches!(phase, Phase::Confirm | Phase::Gap) {
                    let peer = control.peer_cred().map_err(|_| Closed::Session)?;
                    if peer.uid() != self.actor_uid
                        || peer.pid() != Some(super::child_pid(&mut self.actor)?)
                    {
                        return Err(Closed::Session);
                    }
                    // This socket may have been queued before a large source
                    // capture or file readback. Time the frame from first data.
                    control.readable().await.map_err(|_| Closed::Session)?;
                }
                let mut grant = Authorized::accept(
                    control,
                    &mut self.actor,
                    self.actor_uid,
                    self.journal_uid,
                    binding,
                    phase,
                )
                .await?;
                let first = self.children.len();
                for &program in phase.programs() {
                    self.children.push(start(program)?);
                    let child = self.children.last_mut().ok_or(Closed::Session)?;
                    let socket = accept(&self.producers, super::child_pid(child)?, None).await?;
                    let child = self.children.last_mut().ok_or(Closed::Session)?;
                    grant.admit(socket, program.service(), child).await?;
                }
                match (&mut self.children[first..], phase) {
                    ([worker, journal], Phase::Source | Phase::Verify) => {
                        grant.handoff(Some(worker), Some(journal)).await?
                    }
                    ([worker], Phase::Gap) => grant.handoff(Some(worker), None).await?,
                    ([journal], Phase::Confirm) => grant.handoff(None, Some(journal)).await?,
                    _ => return Err(Closed::Session),
                }
            }
            success(&mut self.actor).await?;
            for child in &mut self.children {
                success(child).await?;
            }
            Ok(())
        })
        .await
        .map_err(|_| Closed::Session)?
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn no_replay_starts_a_second_hold() {
        for phase in [Phase::Source, Phase::Confirm, Phase::Gap, Phase::Verify] {
            for program in phase.programs() {
                assert_eq!(program.phase(), phase);
            }
        }
        let programs = |plan: Plan| {
            plan.phases()
                .iter()
                .flat_map(|phase| phase.programs())
                .copied()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            programs(Plan::BeforeArchive),
            [
                Program::WorkerSeal,
                Program::JournalHold,
                Program::JournalConfirm
            ]
        );
        assert_eq!(programs(Plan::ConfirmOnly), [Program::JournalConfirm]);
        assert_eq!(programs(Plan::Gap), [Program::WorkerActuals]);
        assert_eq!(
            programs(Plan::Verify),
            [Program::WorkerHours, Program::JournalHours]
        );
    }

    #[tokio::test]
    async fn teardown_reaps_every_foreground_child_even_before_the_first_poll() {
        use std::{os::unix::net::UnixListener as StdListener, process::Command};
        let listener = || {
            let path = std::env::temp_dir().join(format!("ml-sup-{}", std::process::id()));
            let socket = StdListener::bind(&path).unwrap();
            std::fs::remove_file(path).unwrap();
            socket.set_nonblocking(true).unwrap();
            UnixListener::from_std(socket).unwrap()
        };
        let child = || {
            Command::new("/bin/sleep")
                .arg("30")
                .env_clear()
                .spawn()
                .unwrap()
        };
        let mut supervisor = Supervisor::new(child(), 101, 102, listener(), listener());
        supervisor.children.push(child());
        let ids = [supervisor.actor.id(), supervisor.children[0].id()];
        drop(supervisor);
        for id in ids {
            let pid = rustix::process::Pid::from_raw(id as i32).unwrap();
            assert!(matches!(
                rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG),
                Err(rustix::io::Errno::CHILD)
            ));
        }
    }
}
