//! The maintenance side of the native actor: an authenticated local adapter
//! asks for `<operation_id> <phase>` only and reads the receipt back.
//! Elevation to the PGDATA owner is deployment state; the actor refuses any
//! other euid itself. On staging and production nodes the worker reaches the
//! slot's actor through its socket unit (`SocketActor`, 4-08 S19a); the
//! direct command (`LocalCommandActor`) serves the e5 fixture.
use crate::actor_socket::{ACTOR_SOCKETS, READBACK_ACTOR, socket_path};
use crate::journal_readback::{ActorPhase, NodeSlot, Receipt, Request, socket, verify_receipt};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use uuid::Uuid;

/// Fixed installation path of the actor on every journal node.
pub const ACTOR_PROGRAM: &str = "/usr/local/libexec/metrilark/metrilark-journal-readback";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Node {
    Primary,
    Standby,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActorOutput {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
}

pub type ActorFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ActorOutput, &'static str>> + Send + 'a>>;

pub type HereFuture<'a> = Pin<Box<dyn Future<Output = Result<bool, &'static str>> + Send + 'a>>;

/// One invocation on one node; `timeout` is the remaining budget.
pub trait ReadbackActor: Send + Sync {
    fn run(
        &self,
        node: Node,
        operation_id: Uuid,
        phase: ActorPhase,
        timeout: Duration,
    ) -> ActorFuture<'_>;

    /// Whether this host runs the phases of `node` right now. A node-blind
    /// adapter (one host, the fixtures) runs every phase itself.
    fn runs_here(&self, _node: Node) -> HereFuture<'_> {
        Box::pin(async { Ok(true) })
    }

    /// The same run once the node-aware adapter knows the slot of `node` on
    /// this host. A slot-blind adapter ignores it.
    fn run_slot(
        &self,
        _slot: NodeSlot,
        node: Node,
        operation_id: Uuid,
        phase: ActorPhase,
        timeout: Duration,
    ) -> ActorFuture<'_> {
        self.run(node, operation_id, phase, timeout)
    }
}

/// Deployed adapter (4-08 S19a): the slot's socket unit runs the actor
/// under the PGDATA owner's uid; request, exit code and receipt travel over
/// the connection (`journal_readback::socket`).
#[derive(Clone, Debug)]
pub struct SocketActor {
    directory: String,
}

impl Default for SocketActor {
    fn default() -> Self {
        Self::new(ACTOR_SOCKETS)
    }
}

impl SocketActor {
    /// `directory` holds `journal-readback-<a|b>.sock`.
    pub fn new(directory: impl Into<String>) -> Self {
        Self {
            directory: directory.into(),
        }
    }
}

impl ReadbackActor for SocketActor {
    /// Which socket depends on the slot: only `run_slot` can choose it.
    fn run(&self, _: Node, _: Uuid, _: ActorPhase, _: Duration) -> ActorFuture<'_> {
        Box::pin(async { Err("actor_slot_required") })
    }

    fn run_slot(
        &self,
        slot: NodeSlot,
        _node: Node,
        operation_id: Uuid,
        phase: ActorPhase,
        timeout: Duration,
    ) -> ActorFuture<'_> {
        let path = socket_path(&self.directory, READBACK_ACTOR, slot);
        Box::pin(async move {
            let run = async {
                let stream = tokio::net::UnixStream::connect(&path)
                    .await
                    .map_err(|_| "actor_unavailable")?;
                socket::call(
                    stream,
                    Request {
                        operation_id,
                        phase,
                    },
                )
                .await
            };
            let (exit_code, stdout) = tokio::time::timeout(timeout, run)
                .await
                .map_err(|_| "actor_timeout")??;
            Ok(ActorOutput { exit_code, stdout })
        })
    }
}

/// Product adapter on the node itself: fixed program, two arguments, empty
/// environment, no shell, killed on timeout.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalCommandActor;

impl ReadbackActor for LocalCommandActor {
    fn run(
        &self,
        _node: Node,
        operation_id: Uuid,
        phase: ActorPhase,
        timeout: Duration,
    ) -> ActorFuture<'_> {
        Box::pin(async move {
            let child = tokio::process::Command::new(ACTOR_PROGRAM)
                .arg(operation_id.hyphenated().to_string())
                .arg(phase.as_str())
                .env_clear()
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .output();
            let output = tokio::time::timeout(timeout, child)
                .await
                .map_err(|_| "actor_timeout")?
                .map_err(|_| "actor_spawn")?;
            Ok(ActorOutput {
                exit_code: output.status.code().unwrap_or(-1),
                stdout: output.stdout,
            })
        })
    }
}

/// Exit code and stdout to a verified receipt or a closed refusal code.
pub fn interpret(
    output: &ActorOutput,
    operation_id: Uuid,
    phase: ActorPhase,
    manifest_sha256: &str,
) -> Result<Receipt, &'static str> {
    match output.exit_code {
        0 | 1 => {
            let receipt = verify_receipt(&output.stdout, operation_id, phase, manifest_sha256)?;
            // A repeated call returns the stored receipt and its own verdict.
            Ok(receipt)
        }
        2 => Err("actor_usage"),
        3 => Err("actor_config"),
        4 => Err("actor_identity"),
        5 => Err("actor_unavailable"),
        6 => Err("receipt_conflict"),
        7 => Err("no_space"),
        _ => Err("actor_unknown_exit"),
    }
}

#[cfg(test)]
#[path = "socket_actor_tests.rs"]
mod socket_actor_tests;
