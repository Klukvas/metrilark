//! The node-local steps of a failover and a rejoin (decision 2026-12-18
//! (2)): `metrilark failover run` and `metrilark rejoin` run on the
//! operator machine, which holds the K-6 logins, the provider adapter and
//! the state directory. What only a node can do — stop its writers, count
//! writer sessions, wipe its slot, take the base backup, hold its host
//! record — is a fixed [`NodeStep`] of the host binary installed there,
//! reached over the operator's SSH key, whose forced command accepts
//! nothing else (decision 2026-12-18 (5)).
//!
//! [`SshNodes`] is that channel. It is unproven until the stand drill
//! (O-1/O-9) and refuses to exist for a deployed environment, or when the
//! environment is not named at all.

use std::fs;
use std::future::Future;
use std::net::Ipv4Addr;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::Deserialize;
use tokio::io::AsyncReadExt as _;
use uuid::Uuid;

use super::drain::{Writers, WritersError};
use super::provider::{ProviderFence, fence_holds};
use super::rejoin::{SlotRebuild, WriterStop};
use super::{Deadlines, Stopped};
use crate::restore::core::host_record::Slot;
use crate::restore::core::promote_actor::FenceReceipt;
use crate::restore::core::rejoin::RebuiltVolume;

pub use super::node_step::{FORCED_COMMAND, HOST_BINARY, NodeStep, exit};

/// The longest answer line a step may print.
const MAX_ANSWER: usize = 4096;
/// The ssh client, never looked up on `PATH` (review of S19d, F6).
const SSH: &str = "/usr/bin/ssh";
/// Environments whose nodes nobody keeps (`DeployEnv`, serde names).
const UNDEPLOYED: [&str; 2] = ["development", "test"];

/// Why a node step gave no answer to rely on. Static codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeError {
    /// ssh could not reach the node (its own exit 255): the node may be
    /// gone. Only a fenced node may count this as "no session".
    Unreachable(&'static str),
    /// The node answered "run me again", the step ran out of its time, ssh
    /// could not be started here or was killed here: nothing is known.
    Retry(&'static str),
    /// The step refused, the answer is unreadable, the node's host key is
    /// not the pinned one, or the operator's key file is not safe to use.
    Refused(&'static str),
}

/// Runs one step on the node of `node`; its single line of stdout.
pub trait NodeChannel {
    fn run(
        &mut self,
        node: Slot,
        step: NodeStep,
        operation: Uuid,
    ) -> impl Future<Output = Result<String, NodeError>> + Send;
}

/// One node as the operator's state directory pins it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeTarget {
    pub address: Ipv4Addr,
    /// The node's install: a reinstalled node is a new incarnation with a
    /// new host key, pinned in its own known_hosts file.
    pub incarnation: Uuid,
}

/// Both nodes of one environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeTargets {
    /// The environment the targets belong to (`infra/envs/<name>`).
    pub environment: String,
    pub slot_a: NodeTarget,
    pub slot_b: NodeTarget,
    /// The operator's state directory: `operator-node-key` and
    /// `known_hosts/<slot>-<incarnation>`.
    pub state_dir: PathBuf,
}

/// The operator's SSH to both nodes, through the forced command.
#[derive(Clone, Debug)]
pub struct SshNodes {
    targets: NodeTargets,
}

impl SshNodes {
    /// `local` is this machine's `METRILARK__ENV`. Refused when it is unset
    /// or names another environment than the targets, and for every
    /// environment but development and test until the channel and the host
    /// subcommands are proven on the stand (review of S19c, 2).
    pub fn new(local: Option<&str>, targets: NodeTargets) -> Result<Self, &'static str> {
        let local = local.ok_or("node_environment_unset")?;
        if local != targets.environment {
            return Err("node_environment_mismatch");
        }
        if !UNDEPLOYED.contains(&local) {
            return Err("node_adapter_unproven");
        }
        // ssh expands `%` tokens, `${VAR}` and a leading `~` in the paths
        // built from it (review of S19d, F6).
        let plain = targets.state_dir.to_str().is_some_and(|path| {
            targets.state_dir.is_absolute()
                && !path.starts_with('~')
                && !path
                    .chars()
                    .any(|character| character.is_whitespace() || matches!(character, '%' | '$'))
        });
        if !plain {
            return Err("node_state_dir_invalid");
        }
        Ok(Self { targets })
    }

    pub(crate) fn environment(&self) -> &str {
        &self.targets.environment
    }

    pub(crate) fn installation(&self, slot: Slot) -> Uuid {
        self.target(slot).incarnation
    }

    fn target(&self, node: Slot) -> NodeTarget {
        match node {
            Slot::A => self.targets.slot_a,
            Slot::B => self.targets.slot_b,
        }
    }

    /// The pinned host key of the node's current incarnation.
    pub fn known_hosts(&self, node: Slot) -> PathBuf {
        let target = self.target(node);
        self.targets.state_dir.join("known_hosts").join(format!(
            "{}-{}",
            node.as_str(),
            target.incarnation.hyphenated()
        ))
    }

    /// The ssh argv of one step; nothing in it comes from the caller. No
    /// config file, the pinned host key only, the operator's node key only,
    /// a dead connection noticed within a minute, and no forwarding.
    pub fn argv(&self, node: Slot, step: NodeStep, operation: Uuid) -> Vec<String> {
        let identity = self.identity();
        let mut argv = vec!["-F".to_owned(), "none".to_owned()];
        for option in [
            "BatchMode=yes".to_owned(),
            "ConnectTimeout=15".to_owned(),
            "StrictHostKeyChecking=yes".to_owned(),
            format!("UserKnownHostsFile={}", display(&self.known_hosts(node))),
            "GlobalKnownHostsFile=/dev/null".to_owned(),
            "IdentitiesOnly=yes".to_owned(),
            format!("IdentityFile={}", display(&identity)),
            "ServerAliveInterval=15".to_owned(),
            "ServerAliveCountMax=4".to_owned(),
            // No -L, -R or -D forwarding; with `-F none` there is no config
            // that could add one, and agent and X11 forwarding stay at
            // their default, off.
            "ClearAllForwardings=yes".to_owned(),
        ] {
            argv.push("-o".to_owned());
            argv.push(option);
        }
        argv.push("-T".to_owned());
        argv.push(format!("root@{}", self.target(node).address));
        argv.push(step.line(operation));
        argv
    }

    /// The ssh child of one step, stdin and stdout piped for a session;
    /// stderr is dropped (the recovery sessions read only stdout).
    pub(crate) fn session(
        &self,
        node: Slot,
        step: NodeStep,
        operation: Uuid,
    ) -> Result<tokio::process::Child, NodeError> {
        self.spawn_session(node, step, operation, Stdio::null())
    }

    /// [`Self::session`] with stderr piped too: the caller must drain it
    /// under a cap for as long as the child lives (the rejoin session reads
    /// the node's refusal code from it when it ends before `ready`).
    pub(crate) fn diagnosed_session(
        &self,
        node: Slot,
        step: NodeStep,
        operation: Uuid,
    ) -> Result<tokio::process::Child, NodeError> {
        self.spawn_session(node, step, operation, Stdio::piped())
    }

    fn spawn_session(
        &self,
        node: Slot,
        step: NodeStep,
        operation: Uuid,
        stderr: Stdio,
    ) -> Result<tokio::process::Child, NodeError> {
        self.pinned(node)?;
        let mut command = tokio::process::Command::new(ssh_program(self.environment(), step));
        // Nothing of the operator's environment reaches ssh: no agent
        // socket, no HOME-based config, no `SSH_*` overrides.
        command.env_clear();
        if let NodeStep::RecoveryChoice(slot) = step
            && (self.environment() != "test" || node != slot || operation.is_nil())
        {
            return Err(NodeError::Refused("ledger_choice_stand_only"));
        }
        if inherits_path(self.environment(), step) {
            let path = std::env::var_os("PATH").ok_or(NodeError::Refused("node_path_missing"))?;
            command.env("PATH", path);
        }
        command
            .args(self.argv(node, step, operation))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| NodeError::Retry("ssh_unavailable"))
    }

    /// Both nodes' host keys are pinned and the operator key is safe: the
    /// preflight of a command, before any ssh runs.
    pub fn check_pinned(&self) -> Result<(), &'static str> {
        for node in [Slot::A, Slot::B] {
            self.pinned(node).map_err(|error| match error {
                NodeError::Refused(code)
                | NodeError::Retry(code)
                | NodeError::Unreachable(code) => code,
            })?;
        }
        Ok(())
    }

    fn identity(&self) -> PathBuf {
        self.targets.state_dir.join("operator-node-key")
    }

    /// Checked before ssh runs: a missing or loose key would make ssh fail
    /// with its own 255, which on the fenced node reads as "no sessions";
    /// so the key is a refusal here, never an unreachable node.
    pub(crate) fn pinned(&self, node: Slot) -> Result<(), NodeError> {
        let identity = fs::symlink_metadata(self.identity()).is_ok_and(|metadata| {
            metadata.is_file()
                && metadata.permissions().mode() & 0o777 == 0o600
                && metadata.uid() == rustix::process::geteuid().as_raw()
        });
        if !identity {
            return Err(NodeError::Refused("node_identity_unsafe"));
        }
        if fs::symlink_metadata(self.known_hosts(node)).is_ok_and(|metadata| {
            metadata.is_file()
                && metadata.len() > 0
                && metadata.permissions().mode() & 0o022 == 0
                && metadata.uid() == rustix::process::geteuid().as_raw()
        }) {
            Ok(())
        } else {
            Err(NodeError::Refused("node_host_key_unpinned"))
        }
    }
}

fn display(path: &Path) -> &str {
    // `new` accepted only a UTF-8 state directory without whitespace.
    path.to_str().unwrap_or_default()
}

impl NodeChannel for SshNodes {
    async fn run(
        &mut self,
        node: Slot,
        step: NodeStep,
        operation: Uuid,
    ) -> Result<String, NodeError> {
        self.pinned(node)?;
        let child = tokio::process::Command::new(SSH)
            .env_clear()
            .args(self.argv(node, step, operation))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| NodeError::Retry("ssh_unavailable"))?;
        let (code, stdout, stderr) = tokio::time::timeout(step.deadline(), capped_output(child))
            .await
            .map_err(|_| NodeError::Retry("node_step_timeout"))??;
        answer(code, &stdout, &stderr)
    }
}

/// The exit code and output of `child`, read under a cap while it runs
/// (review of S19d, F6): an answer longer than one line of
/// [`MAX_ANSWER`] is refused as soon as it is seen and the child is killed
/// on drop; only the head of stderr is kept, the rest is drained.
async fn capped_output(
    mut child: tokio::process::Child,
) -> Result<(Option<i32>, Vec<u8>, Vec<u8>), NodeError> {
    let lost = NodeError::Retry("ssh_unavailable");
    let stdout = child.stdout.take().ok_or(lost)?;
    let stderr = child.stderr.take().ok_or(lost)?;
    // The line and its newline.
    let answer = async {
        read_head(stdout, MAX_ANSWER + 1)
            .await
            .map_err(|_| lost)?
            .ok_or(NodeError::Refused("node_answer_unreadable"))
    };
    let diagnostics = async {
        let mut stderr = stderr;
        let mut head = Vec::new();
        (&mut stderr)
            .take(u64::try_from(MAX_ANSWER).unwrap_or(u64::MAX))
            .read_to_end(&mut head)
            .await
            .map_err(|_| lost)?;
        tokio::io::copy(&mut stderr, &mut tokio::io::sink())
            .await
            .map_err(|_| lost)?;
        Ok(head)
    };
    let (stdout, stderr) = tokio::try_join!(answer, diagnostics)?;
    let status = child.wait().await.map_err(|_| lost)?;
    Ok((status.code(), stdout, stderr))
}

/// At most `cap` bytes of `reader` until its end; `None` when it has more.
async fn read_head(
    reader: impl tokio::io::AsyncRead + Unpin,
    cap: usize,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    let limit = u64::try_from(cap).unwrap_or(u64::MAX).saturating_add(1);
    reader.take(limit).read_to_end(&mut bytes).await?;
    Ok((bytes.len() <= cap).then_some(bytes))
}

/// The verdict of one finished ssh run.
pub(crate) fn answer(code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> Result<String, NodeError> {
    match code {
        Some(exit::OK) => {
            let text = std::str::from_utf8(stdout)
                .map_err(|_| NodeError::Refused("node_answer_unreadable"))?;
            let line = text.strip_suffix('\n').unwrap_or(text);
            if line.len() > MAX_ANSWER || line.contains('\n') {
                return Err(NodeError::Refused("node_answer_unreadable"));
            }
            Ok(line.to_owned())
        }
        Some(exit::SSH) if host_key_refused(stderr) => {
            Err(NodeError::Refused("node_host_key_changed"))
        }
        // OpenSSH also exits 255 for authentication or configuration
        // errors. Only a failure to connect can count as a drained node.
        Some(exit::SSH) if stderr.starts_with(b"ssh: connect to host ") => {
            Err(NodeError::Unreachable("node_unreachable"))
        }
        // So does a node step killed by a signal on the node (review of
        // S19d, F7): by design a refusal that closes the run, not a retry.
        Some(exit::SSH) => Err(NodeError::Refused("ssh_connection_unproven")),
        // Killed here (by a signal on this machine), not an answer from
        // the node: nothing is known about it.
        None => Err(NodeError::Retry("ssh_killed")),
        Some(exit::RETRY) => Err(NodeError::Retry("node_step_retry")),
        Some(_) => Err(NodeError::Refused("node_step_refused")),
    }
}

/// A reinstalled node, or another machine at its address: never retried.
fn host_key_refused(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr);
    text.contains("Host key verification failed")
        || text.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
}

/// [`Writers`] over the nodes, behind the fence of `receipt`: only the
/// fenced node may be unreachable, and only after its fence is read back
/// again does its silence count as no session (review of S19c, 1).
pub struct NodeWriters<'a, C, P> {
    channel: C,
    provider: &'a mut P,
    fence: FenceReceipt,
    operation: Uuid,
    deadlines: Deadlines,
}

impl<C, P> std::fmt::Debug for NodeWriters<'_, C, P> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NodeWriters")
            .field("fence", &self.fence)
            .field("operation", &self.operation)
            .finish_non_exhaustive()
    }
}

impl<'a, C, P> NodeWriters<'a, C, P> {
    pub fn new(
        channel: C,
        provider: &'a mut P,
        fence: &FenceReceipt,
        operation: Uuid,
        deadlines: Deadlines,
    ) -> Self {
        Self {
            channel,
            provider,
            fence: fence.clone(),
            operation,
            deadlines,
        }
    }

    pub fn channel(&self) -> &C {
        &self.channel
    }
}

impl<C: NodeChannel + Send, P: ProviderFence + Send> NodeWriters<'_, C, P> {
    /// `step` of each node; a step that names a slot names the node's own
    /// (D4), so a node reached at the other's address refuses it.
    async fn each(
        &mut self,
        step: impl Fn(Slot) -> NodeStep,
        operation: Uuid,
    ) -> Result<u32, WritersError> {
        // The fence may have been inherited. The stop, close and count
        // still belong to one and the same drain operation.
        if operation != self.operation {
            return Err(WritersError::Refused("writer_operation_mismatch"));
        }
        let mut sessions = 0u32;
        for node in [Slot::A, Slot::B] {
            let step = step(node);
            match self.channel.run(node, step, operation).await {
                Ok(answer) if step == NodeStep::WriterSessions => {
                    let count: u32 = answer
                        .parse()
                        .map_err(|_| WritersError::Refused("writer_sessions_unreadable"))?;
                    // The host prints canonical decimal only. A malformed
                    // answer such as "+0" must never grant a drain receipt.
                    if answer != count.to_string() {
                        return Err(WritersError::Refused("writer_sessions_unreadable"));
                    }
                    sessions = sessions.saturating_add(count);
                }
                Ok(answer) if completed(&answer, step, node, operation) => {}
                Ok(_) => return Err(WritersError::Refused("writer_step_unconfirmed")),
                Err(NodeError::Unreachable(_)) if node == self.fence.fenced_slot => {}
                Err(NodeError::Unreachable(code) | NodeError::Retry(code)) => {
                    return Err(WritersError::Unavailable(code));
                }
                Err(NodeError::Refused(code)) => return Err(WritersError::Refused(code)),
            }
        }
        Ok(sessions)
    }
}

impl<C: NodeChannel + Send, P: ProviderFence + Send> Writers for NodeWriters<'_, C, P> {
    async fn stop_applications(&mut self, operation: Uuid) -> Result<(), WritersError> {
        self.each(NodeStep::StopWriters, operation).await.map(drop)
    }
    async fn close_pools(&mut self, operation: Uuid) -> Result<(), WritersError> {
        self.each(|_| NodeStep::ClosePools, operation)
            .await
            .map(drop)
    }
    async fn writer_sessions(&mut self) -> Result<u32, WritersError> {
        let held = fence_holds(
            self.provider,
            self.fence.fenced_slot,
            self.fence.operation,
            &self.deadlines,
        )
        .await;
        if let Err(stopped) = held {
            return Err(match stopped {
                Stopped::Retry(code) => WritersError::Unavailable(code),
                Stopped::Closed(code) => WritersError::Refused(code),
                Stopped::Seed(_) => WritersError::Refused("fence_lost"),
            });
        }
        let operation = self.operation;
        self.each(|_| NodeStep::WriterSessions, operation).await
    }
}

/// [`WriterStop`] on the node of the slot being rejoined, over the same
/// channel (target and pinned key) as the rejoin's session.
///
/// One `stop-writers` of the rejoin's operation, sent to `slot`'s node
/// only, never a drain of both nodes ([`NodeWriters`]): the other node runs
/// the live writer. Success is only the node's done line naming that step,
/// slot and operation, so a channel that reached another node than the
/// slot's is CLOSED, never taken as stopped. No retry here: a lost answer
/// is the operator's `Retry`, and the node step is idempotent.
///
/// Whoever wires it builds `NodeStop` and `NodeRecords::open` from the same
/// [`SshNodes`] instance (or a clone of it) for the same slot. The step
/// line carries the slot (D4): a node that carries another slot refuses
/// with `slot_not_on_this_node` before it stops anything.
#[derive(Debug)]
pub struct NodeStop<C> {
    pub channel: C,
}

impl<C: NodeChannel + Send> WriterStop for NodeStop<C> {
    async fn stop_writers(&mut self, slot: Slot, operation: Uuid) -> Result<(), Stopped> {
        let step = NodeStep::StopWriters(slot);
        let answer = self
            .channel
            .run(slot, step, operation)
            .await
            .map_err(stopped)?;
        if completed(&answer, step, slot, operation) {
            Ok(())
        } else {
            Err(Stopped::Closed("writer_step_unconfirmed"))
        }
    }
}

/// [`SlotRebuild`] on the node of the slot being rebuilt.
#[derive(Debug)]
pub struct NodeRebuild<C> {
    pub channel: C,
}

/// The done line of a one-shot step (`host::steps::done`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DoneAnswer {
    step: String,
    slot: String,
    operation: Uuid,
    done: bool,
}

pub(crate) fn completed(answer: &str, step: NodeStep, slot: Slot, operation: Uuid) -> bool {
    serde_json::from_str::<DoneAnswer>(answer).is_ok_and(|done| {
        done.step == step.name()
            && done.slot == slot.as_str()
            && done.operation == operation
            && done.done
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VolumeAnswer {
    slot: String,
    incarnation: Uuid,
    wiped: bool,
    basebackup_activation: Uuid,
    basebackup_start_lsn: u64,
}

impl<C: NodeChannel + Send> SlotRebuild for NodeRebuild<C> {
    /// Wiped only when the node's done line names this step, slot and
    /// operation (review of S19d, F4): any other exit-0 output is no proof.
    async fn wipe(&mut self, slot: Slot, operation: Uuid) -> Result<(), Stopped> {
        let step = NodeStep::Wipe(slot);
        let answer = self
            .channel
            .run(slot, step, operation)
            .await
            .map_err(stopped)?;
        if completed(&answer, step, slot, operation) {
            Ok(())
        } else {
            Err(Stopped::Closed("wipe_answer_unreadable"))
        }
    }
    async fn basebackup(
        &mut self,
        slot: Slot,
        source: Slot,
        operation: Uuid,
    ) -> Result<RebuiltVolume, Stopped> {
        let answer = self
            .channel
            .run(slot, NodeStep::Basebackup { slot, source }, operation)
            .await
            .map_err(stopped)?;
        let unreadable = Stopped::Closed("basebackup_answer_unreadable");
        let volume: VolumeAnswer = serde_json::from_str(&answer).map_err(|_| unreadable.clone())?;
        if Slot::parse(&volume.slot) != Some(slot) {
            return Err(unreadable);
        }
        Ok(RebuiltVolume {
            slot,
            incarnation: volume.incarnation,
            wiped: volume.wiped,
            basebackup_activation: volume.basebackup_activation,
            basebackup_start_lsn: volume.basebackup_start_lsn,
        })
    }
}

/// Whether an ssh child gets the program path. Only a `test-hooks` build
/// has this branch, which the release check forbids, and even there only
/// for the recovery steps (an allow-list: a new step stays off) when the
/// operator's own `METRILARK__ENV` is "test". The recovery operator holds
/// database credentials, and the run-time variable alone would be no
/// boundary: whoever sets it can set PATH too.
#[cfg(feature = "test-hooks")]
fn inherits_path(environment: &str, step: NodeStep) -> bool {
    environment == "test"
        && matches!(
            step,
            NodeStep::RecoveryChoice(_)
                | NodeStep::RecoverySession(_)
                | NodeStep::RecoveryQuiet(_)
                | NodeStep::RecoveryProbe(_)
        )
}

/// A release build never passes the program path to ssh.
#[cfg(not(feature = "test-hooks"))]
const fn inherits_path(_environment: &str, _step: NodeStep) -> bool {
    false
}

/// `/usr/bin/ssh`, except where [`inherits_path`] holds in a `test-hooks`
/// build: the test stand replaces the node with an `ssh` fixture found on
/// the program path, which an absolute program would bypass.
#[cfg(feature = "test-hooks")]
fn ssh_program(environment: &str, step: NodeStep) -> &'static str {
    if inherits_path(environment, step) {
        // Keeps the build marker next to this branch, so a binary that
        // carries it fails scripts/ci/release_features.py.
        std::hint::black_box(metrilark_core::test_hooks::marker());
        "ssh"
    } else {
        SSH
    }
}

/// A release build runs ssh only as `/usr/bin/ssh`.
#[cfg(not(feature = "test-hooks"))]
const fn ssh_program(_environment: &str, _step: NodeStep) -> &'static str {
    SSH
}

/// A node error as the operator's verdict: only the node's refusal (or an
/// unprovable answer) closes the run; an unreachable node is never success.
pub(crate) fn stopped(error: NodeError) -> Stopped {
    match error {
        NodeError::Unreachable(code) | NodeError::Retry(code) => Stopped::Retry(code),
        NodeError::Refused(code) => Stopped::Closed(code),
    }
}

#[cfg(test)]
#[path = "node_tests.rs"]
mod tests;

#[cfg(test)]
mod capped_tests {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use super::{MAX_ANSWER, NodeError, capped_output};

    fn shell(script: &str) -> tokio::process::Child {
        tokio::process::Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("sh")
    }

    /// An endless answer is refused once it passes the cap, not read to
    /// its end or to the step's deadline (F6).
    #[tokio::test]
    async fn an_oversize_answer_is_refused_while_it_is_read() {
        let started = Instant::now();
        let outcome = capped_output(shell("yes")).await;
        assert_eq!(outcome, Err(NodeError::Refused("node_answer_unreadable")));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// A long stderr keeps only its head and never blocks the answer.
    #[tokio::test]
    async fn a_long_stderr_is_drained_and_the_answer_kept() {
        let script = format!("head -c {} /dev/zero >&2; echo 3", MAX_ANSWER * 64);
        let (code, stdout, stderr) = capped_output(shell(&script)).await.expect("output");
        assert_eq!((code, stdout.as_slice()), (Some(0), b"3\n".as_slice()));
        assert_eq!(stderr.len(), MAX_ANSWER, "only the head of stderr is kept");
        let (_, _, head) = capped_output(shell("echo 'ssh: connect to host x' >&2"))
            .await
            .expect("output");
        assert!(head.starts_with(b"ssh: connect to host "));
    }
}
