//! The node's Compose services, through the node's own wrapper
//! (`/opt/metrilark/host/compose.sh`, which pins the project, the rendered
//! file and the journal profile). Recovery also checks local container
//! metadata for those exact instances. Fixed commands only.

mod recovery;

use std::io::Read as _;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::HostError;
use crate::restore::core::host_record::Slot;
use crate::restore::core::promote_actor::Pgdata;

const COMPOSE: &str = "/opt/metrilark/host/compose.sh";
/// The node's control-plane PostgreSQL (`deploy/main.yml`, `secondary.yml`).
pub const CONTROL_PG: &str = "control-pg";
/// control-pg's PGDATA inside its container and the account it runs as.
const CONTROL_PGDATA: &str = "/var/lib/postgresql/data";
const CONTROL_USER: &str = "999";
/// The longest `pg_controldata` listing read; a real one is about 2 KiB.
const CONTROL_DATA_LIMIT: u64 = 16 * 1024;
/// How long `pg_ctl promote -w` waits for the end of recovery, in seconds:
/// both clusters fit the promote step's five minutes.
const PROMOTE_WAIT_SECONDS: &str = "90";
/// The applications that hold journal pools (drain.rs).
pub const APPLICATIONS: [&str; 4] = ["api", "ingest", "worker", "salt-rotator"];

/// The slot's journal-guard, a writer of the reserve's list too.
pub fn guard(slot: Slot) -> String {
    format!("journal-guard-{}", side(slot))
}

pub fn journal(slot: Slot) -> String {
    format!("journal-pg-{}", side(slot))
}

const fn side(slot: Slot) -> &'static str {
    match slot {
        Slot::A => "a",
        Slot::B => "b",
    }
}

/// A PostgreSQL cluster on this node that `promote` may touch: the slot's
/// journal or the node's control-pg. Nothing else can be named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cluster {
    Journal(Slot),
    Control,
}

impl Cluster {
    /// The Compose service, the account inside it and its PGDATA: fixed
    /// for each cluster (the journal's account is its slot's owner,
    /// `journal.slot_*_uid` of `infra/envs/*/values.toml`).
    fn target(self) -> (String, String, &'static str) {
        match self {
            Self::Journal(slot) => (
                journal(slot),
                super::NodePaths::production()
                    .slot_owners
                    .of(slot)
                    .to_string(),
                Pgdata::of(slot).path(),
            ),
            Self::Control => (
                CONTROL_PG.to_owned(),
                CONTROL_USER.to_owned(),
                CONTROL_PGDATA,
            ),
        }
    }

    pub fn service(self) -> String {
        self.target().0
    }
}

/// What a step may do to the node's services.
pub trait Services {
    /// Services of this node's rendered Compose file and profile.
    fn present(&mut self) -> Result<Vec<String>, HostError>;
    fn running(&mut self) -> Result<Vec<String>, HostError>;
    /// Services with an instance in any state but `exited` or `created`
    /// (review of the node program, B2): a paused, restarting, removing or
    /// dead writer, or a state this program does not know, is not closed.
    fn unclosed(&mut self) -> Result<Vec<String>, HostError>;
    /// Include non-running instances so a paused writer cannot look absent.
    fn recovery_instances(&mut self, _slot: Slot) -> Result<[u8; 32], HostError> {
        Err(HostError::Fault("compose_instances_unavailable"))
    }
    fn stop(&mut self, services: &[String]) -> Result<(), HostError>;
    fn start(&mut self, service: &str, recreate: bool) -> Result<(), HostError>;
    /// The cluster's `pg_controldata` listing, read inside its container.
    fn control_data(&mut self, _cluster: Cluster) -> Result<String, HostError> {
        Err(HostError::Fault("control_data_unavailable"))
    }
    /// `pg_ctl promote -w` of the cluster, inside its container.
    fn promote(&mut self, _cluster: Cluster) -> Result<(), HostError> {
        Err(HostError::Fault("promote_unavailable"))
    }
}

/// The real node. Every Compose call ends by `deadline`: ssh does not
/// stop a remote command whose operator went away, so a hung `docker
/// compose` would otherwise outlive the step (and its record lock).
#[derive(Debug)]
pub struct Compose {
    program: &'static str,
    deadline: Instant,
}

/// How often a running Compose call is polled for its end.
const POLL: Duration = Duration::from_millis(100);
/// How long the output may take to close after the group was killed.
const KILLED_GRACE: Duration = Duration::from_secs(2);

impl Compose {
    /// Calls bounded by `budget` from now.
    pub fn within(budget: Duration) -> Self {
        Self::of(COMPOSE, budget)
    }

    const fn of_at(program: &'static str, deadline: Instant) -> Self {
        Self { program, deadline }
    }

    fn of(program: &'static str, budget: Duration) -> Self {
        Self::of_at(program, Instant::now() + budget)
    }

    /// The wrapper runs in its own process group (review of S19d, F5):
    /// `docker` starts the compose plugin as a child that holds stdout too,
    /// so killing `docker` alone would leave the pipe open past the deadline.
    /// Every Compose call goes through the same launcher as the recovery
    /// inspection ([`recovery::local`]): a cleared environment, a fixed
    /// `PATH`, the local Docker socket and the project name, so the
    /// stopping, starting and promoting calls address one and the same
    /// Compose project whatever ssh handed the forced command.
    fn run(&self, arguments: &[&str]) -> Result<String, HostError> {
        self.capture(recovery::local(self.program).args(arguments), None)
    }

    fn capture(&self, command: &mut Command, limit: Option<u64>) -> Result<String, HostError> {
        if Instant::now() >= self.deadline {
            return Err(HostError::Retry("compose_timeout"));
        }
        let mut child = command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| HostError::Fault("compose_unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or(HostError::Fault("compose_unavailable"))?;
        // Read on the side so a full pipe cannot stall the wait below, and
        // over a channel so the read can be given up at the deadline.
        let (sender, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut text = Vec::new();
            // The receiver is gone only when the step already gave up.
            let mut reader = stdout.take(limit.map_or(u64::MAX, |n| n.saturating_add(1)));
            let _ = sender.send(reader.read_to_end(&mut text).map(|_| text));
        });
        let status = self.wait(&mut child)?;
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        let text = match output.recv_timeout(remaining) {
            Ok(text) => text.map_err(|_| HostError::Retry("compose_failed"))?,
            Err(_) => {
                // The wrapper ended but something of its group still holds stdout.
                kill_group(&child);
                return Err(HostError::Retry("compose_timeout"));
            }
        };
        if !status.success() || limit.is_some_and(|n| text.len() as u64 > n) {
            return Err(HostError::Retry("compose_failed"));
        }
        String::from_utf8(text).map_err(|_| HostError::Fault("compose_answer_unreadable"))
    }

    fn wait(&self, child: &mut Child) -> Result<ExitStatus, HostError> {
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Ok(status),
                Ok(None) if Instant::now() < self.deadline => std::thread::sleep(POLL),
                Ok(None) => {
                    kill_group(child);
                    // The wait reaps the wrapper; its status is not needed.
                    let _ = child.wait();
                    std::thread::sleep(KILLED_GRACE.min(POLL));
                    return Err(HostError::Retry("compose_timeout"));
                }
                Err(_) => return Err(HostError::Fault("compose_unwaitable")),
            }
        }
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

/// SIGKILL to the wrapper's whole process group. A group already gone
/// (ESRCH) is the outcome wanted; nothing else can be done about another error.
fn kill_group(child: &Child) {
    let group = rustix::process::Pid::from_child(child);
    let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
}

impl Services for Compose {
    fn present(&mut self) -> Result<Vec<String>, HostError> {
        self.run(&["config", "--services"])
            .map(|text| Self::lines(&text))
    }
    fn running(&mut self) -> Result<Vec<String>, HostError> {
        self.run(&["ps", "--status", "running", "--services"])
            .map(|text| Self::lines(&text))
    }
    fn unclosed(&mut self) -> Result<Vec<String>, HostError> {
        self.run(&["ps", "--all", "--format", "{{.Service}} {{.State}}"])
            .and_then(|text| unclosed_services(&text))
    }
    fn recovery_instances(&mut self, slot: Slot) -> Result<[u8; 32], HostError> {
        recovery::observe(self, slot)
    }
    fn stop(&mut self, services: &[String]) -> Result<(), HostError> {
        if services.is_empty() {
            return Ok(());
        }
        let mut arguments = vec!["stop"];
        arguments.extend(services.iter().map(String::as_str));
        self.run(&arguments).map(drop)
    }
    fn start(&mut self, service: &str, recreate: bool) -> Result<(), HostError> {
        let mut arguments = vec!["up", "--detach", "--no-deps", "--wait"];
        if recreate {
            arguments.push("--force-recreate");
        }
        arguments.push(service);
        self.run(&arguments).map(drop)
    }
    fn control_data(&mut self, cluster: Cluster) -> Result<String, HostError> {
        let (service, user, pgdata) = cluster.target();
        let program = ["pg_controldata", "-D", pgdata];
        self.capture(
            recovery::local(self.program).args(exec(&service, &user, &program)),
            Some(CONTROL_DATA_LIMIT),
        )
    }
    fn promote(&mut self, cluster: Cluster) -> Result<(), HostError> {
        let (service, user, pgdata) = cluster.target();
        let program = [
            "pg_ctl",
            "promote",
            "-w",
            "-t",
            PROMOTE_WAIT_SECONDS,
            "-D",
            pgdata,
        ];
        self.capture(
            recovery::local(self.program).args(exec(&service, &user, &program)),
            Some(CONTROL_DATA_LIMIT),
        )
        .map(drop)
    }
}

/// `compose exec` of one fixed program in `service` as `user`: no TTY, the
/// C locale so the listing is the one the parser knows, nothing else.
fn exec<'a>(service: &'a str, user: &'a str, program: &[&'a str]) -> Vec<&'a str> {
    let mut arguments = vec!["exec", "-T", "-e", "LC_ALL=C", "-u", user, service];
    arguments.extend_from_slice(program);
    arguments
}

/// The states in which an instance holds nothing open.
const CLOSED_STATES: [&str; 2] = ["exited", "created"];

/// The services of `ps --all` lines (`<service> <state>`) whose instance is
/// in any state but a closed one; a line of another shape is unreadable.
fn unclosed_services(listing: &str) -> Result<Vec<String>, HostError> {
    let mut unclosed = Vec::new();
    for line in listing.lines().filter(|line| !line.is_empty()) {
        let mut fields = line.split(' ');
        let (Some(service), Some(state), None) = (fields.next(), fields.next(), fields.next())
        else {
            return Err(HostError::Retry("compose_states_unreadable"));
        };
        if service.is_empty() || state.is_empty() {
            return Err(HostError::Retry("compose_states_unreadable"));
        }
        if !CLOSED_STATES.contains(&state) && !unclosed.iter().any(|seen| seen == service) {
            unclosed.push(service.to_owned());
        }
    }
    Ok(unclosed)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Compose, HostError, unclosed_services};

    /// Only `exited` and `created` count as closed; any other state, known
    /// or not, keeps the service on the list (B2).
    #[test]
    fn every_state_but_exited_or_created_is_unclosed() {
        let listing = "api exited\ningest created\nworker paused\nsalt-rotator restarting\n\
                       journal-guard-a removing\napi dead\nworker running\nother Up-2-hours\n";
        assert_eq!(
            unclosed_services(listing),
            Ok(
                ["worker", "salt-rotator", "journal-guard-a", "api", "other"]
                    .map(str::to_owned)
                    .to_vec()
            )
        );
        assert_eq!(unclosed_services("api exited\n"), Ok(Vec::new()));
        for bad in ["api", "api exited now", " exited"] {
            assert_eq!(
                unclosed_services(bad),
                Err(HostError::Retry("compose_states_unreadable")),
                "{bad}"
            );
        }
    }

    /// A grandchild that keeps stdout open past the deadline is killed
    /// with its group, and the call returns at about the deadline (F5).
    #[test]
    fn a_hung_call_is_killed_with_its_whole_group() {
        let compose = Compose::of("/bin/sh", Duration::from_millis(500));
        let started = Instant::now();
        let outcome = compose.run(&["-c", "sleep 30 & sleep 30"]);
        assert_eq!(outcome, Err(HostError::Retry("compose_timeout")));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "returned after {:?}",
            started.elapsed()
        );
    }

    /// The wrapper exits while its grandchild still holds stdout: the
    /// read is given up at the deadline, not waited out.
    #[test]
    fn an_exited_wrapper_whose_grandchild_holds_stdout_times_out() {
        let compose = Compose::of("/bin/sh", Duration::from_millis(500));
        let started = Instant::now();
        let outcome = compose.run(&["-c", "sleep 30 & echo api"]);
        assert_eq!(outcome, Err(HostError::Retry("compose_timeout")));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn an_expired_step_never_starts_another_command() {
        let compose = Compose::of("/nonexistent/compose", Duration::ZERO);
        assert_eq!(
            compose.run(&["stop"]),
            Err(HostError::Retry("compose_timeout"))
        );
    }

    /// Nothing of this process's environment reaches a Compose call: only
    /// the launcher's allow-list.
    #[test]
    fn a_compose_call_sees_only_the_allow_listed_environment() {
        let compose = Compose::of("/usr/bin/env", Duration::from_secs(10));
        let text = compose.run(&[]).expect("environment");
        let mut names: Vec<&str> = text
            .lines()
            .filter_map(|line| line.split_once('=').map(|(name, _)| name))
            .collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["COMPOSE_PROJECT_NAME", "DOCKER_HOST", "HOME", "PATH"]
        );
        assert!(text.contains("HOME=/root\n"), "{text}");
        assert!(text.contains("COMPOSE_PROJECT_NAME=metrilark\n"), "{text}");
        assert!(text.contains("PATH=/usr/bin:/bin\n"), "{text}");
    }

    #[test]
    fn a_quick_call_answers_its_lines() {
        let compose = Compose::of("/bin/sh", Duration::from_secs(10));
        let text = compose
            .run(&["-c", "echo api; echo ingest"])
            .expect("answer");
        assert_eq!(Compose::lines(&text), ["api", "ingest"]);
    }
}
