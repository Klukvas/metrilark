//! `metrilark-host` (4-08 S19d, decision 2026-12-18 (2) and (5)): the node
//! side of the operator's failover and rejoin. It runs as the forced
//! command of the operator's node key, `metrilark-host --ssh`, parses
//! `SSH_ORIGINAL_COMMAND` with the same grammar the operator builds it
//! with ([`NodeStep`]) and refuses everything else: no shell, no path, no
//! free argument. Each step checks the node's own state before it acts,
//! prints one line on stdout, and exits with [`exit`] codes — never 255,
//! which ssh keeps for "no answer".
//!
//! Two properties are by design (review of S19d, F7 and F8):
//! * A step killed by a signal (OOM killer, an administrator's `kill`)
//!   makes ssh exit 255, and the operator reads that as a refusal that
//!   closes the run, never as a retry or a success: nothing proves what
//!   the killed step did, so a person looks before anything continues.
//! * `close-services`, `stop-writers` and `writer-sessions` accept any
//!   operation UUID. They only stop or count, and whoever holds the forced
//!   command's key may stop this node's services; the destructive, the
//!   promoting and the opening steps check the operation against the
//!   node's own record and markers. `close-services` and `stop-writers`
//!   name the slot of the node addressed (decision D4) and refuse another
//!   before they stop anything; `cluster-status` and `host-record` only
//!   read and accept any operation too.
//!
//! The recovery steps (`recovery-session`, `recovery-probe`,
//! `recovery-quiet`, used by restore step 9) are gated twice (review of the
//! recovery channel, items 1 and 4): before anything is read from stdin,
//! the node's own root-owned `node-environment` file must say `test`; then
//! the step takes [`recovery_hold::RecoveryHold`] for its whole life.
//!
//! Locks on a node: `host.lock` of the slot directory and the slot-change
//! lock of the state directory. The recovery steps and the rejoin session
//! take `host.lock` first, then the slot-change lock; the opening steps
//! and the wipe take only the slot-change lock and test `host.lock`; the
//! cut store takes the slot-change lock first. Every acquisition is a
//! try-lock that answers busy (`promote` too: it holds the slot-change
//! lock and only tests `host.lock`), except one: the rejoin session's final wait
//! for the slot-change lock while it holds `host.lock`. A step that holds
//! the slot-change lock never waits for `host.lock`, so no cycle can form.
//! A new blocking acquisition must keep `host.lock` before the slot-change
//! lock.

pub mod cut_store;
mod handles;
mod node;
mod promote;
pub mod recovery;
mod recovery_hold;
mod services;
mod session;
mod steps;
mod writer_sessions;

#[cfg(test)]
mod tests;

use std::io::Write as _;
use std::process::ExitCode;

use uuid::Uuid;

use crate::fencing::node_step::{NodeStep, SESSION_LIMIT, exit};
use crate::restore::core::host_record::Slot;
pub use node::{Node, NodePaths, SlotOwners};
pub use services::{Compose, Services};

/// What the node leaves of a step's deadline for its answer to travel.
const COMPOSE_MARGIN: std::time::Duration = std::time::Duration::from_secs(10);

/// Why a step did not run. Static codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostError {
    Usage(&'static str),
    Refused(&'static str),
    Retry(&'static str),
    Fault(&'static str),
}

impl HostError {
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Usage(_) => exit::USAGE,
            Self::Refused(_) => exit::REFUSED,
            Self::Retry(_) => exit::RETRY,
            Self::Fault(_) => exit::FAULT,
        }
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::Usage(code) | Self::Refused(code) | Self::Retry(code) | Self::Fault(code) => code,
        }
    }
}

/// The step line of this run: `--ssh` takes it from `SSH_ORIGINAL_COMMAND`,
/// otherwise the words after the binary are the line.
pub fn step_line(arguments: &[String], ssh_command: Option<&str>) -> Result<String, HostError> {
    match arguments {
        [flag] if flag == "--ssh" => ssh_command
            .map(str::to_owned)
            .ok_or(HostError::Usage("ssh_command_missing")),
        [] => Err(HostError::Usage("step_missing")),
        words => Ok(words.join(" ")),
    }
}

/// The binary's entry: one step, one line, one exit code.
pub fn main_entry() -> ExitCode {
    // A panic must not end the process by a signal: ssh would report 255.
    let outcome =
        std::panic::catch_unwind(run_main).unwrap_or(Err(HostError::Fault("host_panicked")));
    let code = match outcome {
        Ok(line) => {
            let mut stdout = std::io::stdout().lock();
            match writeln!(stdout, "{line}").and_then(|()| stdout.flush()) {
                Ok(()) => exit::OK,
                Err(_) => exit::FAULT,
            }
        }
        Err(error) => {
            let line = serde_json::json!({"event": "node_step_refused", "code": error.code()});
            // stderr is the only channel left; nothing to do if it is gone.
            let _ = writeln!(std::io::stderr(), "{line}");
            error.exit_code()
        }
    };
    ExitCode::from(u8::try_from(code).unwrap_or(70))
}

fn run_main() -> Result<String, HostError> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let ssh_command = std::env::var("SSH_ORIGINAL_COMMAND").ok();
    let line = step_line(&arguments, ssh_command.as_deref())?;
    let (step, operation) = NodeStep::parse(&line).map_err(HostError::Usage)?;
    let node = Node::load(&NodePaths::production())?;
    // The node's own share of the step's deadline, a little under the
    // operator's, so the answer arrives before the operator gives up.
    let budget = step.deadline().saturating_sub(COMPOSE_MARGIN);
    run_step(&node, &mut Compose::within(budget), step, operation)
}

/// One parsed step on this node.
pub fn run_step(
    node: &Node,
    services: &mut impl Services,
    step: NodeStep,
    operation: Uuid,
) -> Result<String, HostError> {
    match step {
        NodeStep::WriterSessions => writer_sessions::count(node),
        NodeStep::RecoverySession(slot)
        | NodeStep::RecoveryProbe(slot)
        | NodeStep::RecoveryQuiet(slot) => {
            // Before stdin, before the registration: nothing of the
            // caller's is read on a node that is not a test node.
            let hold = recovery_hold::RecoveryHold::gated(node, slot)?;
            recovery_step(node, &hold, services, step, operation)?;
            Ok(steps::done(node, step, operation))
        }
        NodeStep::RejoinSession(slot) => {
            rejoin_session(node, services, slot, operation, SESSION_LIMIT)?;
            Ok(steps::done(node, step, operation))
        }
        _ => steps::run(node, services, step, operation),
    }
}

/// One recovery step under `hold`, within the node's share of its deadline.
fn recovery_step(
    node: &Node,
    hold: &recovery_hold::RecoveryHold,
    services: &mut impl Services,
    step: NodeStep,
    operation: Uuid,
) -> Result<(), HostError> {
    let runtime = runtime()?;
    let result = runtime.block_on(async {
        tokio::time::timeout(step.deadline().saturating_sub(COMPOSE_MARGIN), async {
            match step {
                NodeStep::RecoveryQuiet(_) => {
                    recovery::quiet_node(node, hold, operation, services).await
                }
                NodeStep::RecoveryProbe(_) => recovery::probe_node(node, hold, operation).await,
                _ => recovery::serve(node, hold, operation).await,
            }
        })
        .await
    });
    // A timed-out SSH peer can leave the stdin reader blocked.
    // The one-shot host command must still return its refusal.
    runtime.shutdown_background();
    result
        .map_err(|_| HostError::Retry("recovery_session_timeout"))?
        .map_err(|_| HostError::Refused("recovery_session_closed"))
}

/// The rejoin session over this process's stdin and stdout, ended within
/// `limit`. Like the recovery steps, the runtime is shut down in the
/// background (review of S19d, F3): after a deadline or a write error the
/// blocking stdin reader of a half-open peer never returns, and a normal
/// drop of the runtime would wait for it forever.
pub(super) fn rejoin_session(
    node: &Node,
    services: &mut impl Services,
    slot: Slot,
    operation: Uuid,
    limit: std::time::Duration,
) -> Result<(), HostError> {
    let runtime = runtime()?;
    let result = runtime.block_on(async {
        let deadline = tokio::time::Instant::now() + limit;
        let mut reader = tokio::io::BufReader::new(tokio::io::stdin());
        let mut writer = tokio::io::stdout();
        session::serve(
            node,
            slot,
            operation,
            services,
            &mut reader,
            &mut writer,
            deadline,
        )
        .await
    });
    runtime.shutdown_background();
    result
}

fn runtime() -> Result<tokio::runtime::Runtime, HostError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|_| HostError::Fault("runtime_unavailable"))
}
