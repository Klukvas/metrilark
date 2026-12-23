//! The operator's side of a rejoin session (decision 2026-12-18 (1)):
//! [`NodeRecords`] is the [`HostRecords`] the rejoin core uses for a host
//! record that lives on another node. One SSH session runs the node's
//! `rejoin-session` step, which holds the slot's lock until the session
//! ends; every read and replace goes over it ([`super::record_wire`]).
//!
//! A dropped session releases the lock on the node, so nothing it said
//! may be relied on afterwards: every later call fails, and the run is
//! refused (CLOSED), not retried — another process may have taken the
//! lock meanwhile. The code says whether a replace was already sent
//! (`host_record_session_lost` / `host_record_session_lost_after_write`),
//! so the operator knows whether the node's record may have changed.
//!
//! A session the node refuses before `ready` ends with the host binary's
//! exit code and one JSON line on stderr; [`ended`] turns them into the
//! operator's verdict through a fixed allowlist of codes, so nothing the
//! node or ssh prints is ever shown to the operator.

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, BufReader};
use tokio::process::{Child, ChildStderr};
use tokio::sync::Mutex;
use tokio::time::Instant;
use uuid::Uuid;

use super::Stopped;
use super::node::{SshNodes, answer, stopped};
use super::node_step::{NodeStep, exit};
use super::record_wire::{FrameError, Request, Response, read_frame, write_frame};
use crate::restore::core::allocator::AllocatorError;
use crate::restore::core::host_record::{HostRecord, HostRecords, Slot};

/// How long the node may take to take the lock and answer `ready`.
const READY_TIMEOUT: Duration = Duration::from_secs(60);
/// How long one read or replace may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a session whose stream ended before `ready` may take to exit.
const EXIT_WAIT: Duration = Duration::from_secs(5);
/// The head of the session's stderr kept for its refusal code; the rest is
/// read and dropped, so the node never blocks on a full pipe.
const STDERR_HEAD: usize = 4096;
/// The node's refusals before `ready` (`host::session::serve`,
/// `Node::load`, `Node::own`) the operator is shown by name, as CLOSED.
const REFUSED_BEFORE_READY: [&str; 5] = [
    "host_lock_absent",
    "host_lock_not_a_file",
    "slot_not_on_this_node",
    "node_slot_unknown",
    "host_state_dir_untrusted",
];
/// The node's "run me again" before `ready`, shown by name as `Retry`.
const RETRY_BEFORE_READY: [&str; 4] = [
    "host_record_busy",
    "host_record_io",
    "slot_change_busy",
    "rejoin_marker_busy",
];
const UNAVAILABLE: &str = "rejoin_session_unavailable";
const LOST: &str = "host_record_session_lost";
const LOST_AFTER_WRITE: &str = "host_record_session_lost_after_write";

type Reader = BufReader<Box<dyn AsyncRead + Send + Unpin>>;
type Writer = Box<dyn AsyncWrite + Send + Unpin>;

struct Link {
    reader: Reader,
    writer: Writer,
    written: bool,
    lost: bool,
    // Killed with the session (kill_on_drop), which releases the node's lock.
    _session: Option<Session>,
}

/// The session's ssh child and the drain of its stderr. Dropped together:
/// the child is killed (kill_on_drop) and the drain task aborted, on every
/// path, so neither outlives the session.
struct Session {
    child: Child,
    stderr: Option<StderrDrain>,
}

impl Session {
    fn new(mut child: Child) -> Self {
        let stderr = child.stderr.take().map(StderrDrain::start);
        Self { child, stderr }
    }

    /// What the node left on stderr so far, at most [`STDERR_HEAD`] bytes.
    fn stderr_head(&self) -> Vec<u8> {
        self.stderr
            .as_ref()
            .map(|drain| {
                drain
                    .head
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            })
            .unwrap_or_default()
    }
}

/// Reads the session's stderr to its end, keeping only its head.
struct StderrDrain {
    head: Arc<std::sync::Mutex<Vec<u8>>>,
    task: tokio::task::JoinHandle<()>,
}

impl StderrDrain {
    fn start(stderr: ChildStderr) -> Self {
        let head = Arc::new(std::sync::Mutex::new(Vec::new()));
        let task = tokio::spawn(drain(stderr, Arc::clone(&head)));
        Self { head, task }
    }
}

impl Drop for StderrDrain {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn drain(mut stderr: ChildStderr, head: Arc<std::sync::Mutex<Vec<u8>>>) {
    let mut chunk = [0u8; 1024];
    // A read error ends the drain like the end of the stream: the head
    // read so far is all there is, and a missing code reads as the
    // generic one, never as success.
    while let Ok(read @ 1..) = stderr.read(&mut chunk).await {
        let mut head = head.lock().unwrap_or_else(PoisonError::into_inner);
        let room = STDERR_HEAD.saturating_sub(head.len());
        head.extend_from_slice(&chunk[..read.min(room)]);
    }
}

impl Link {
    fn lost_error(&self) -> AllocatorError {
        AllocatorError::Record(if self.written { LOST_AFTER_WRITE } else { LOST })
    }
}

/// The host record of `slot`, locked on its node by this session.
pub struct NodeRecords {
    slot: Slot,
    link: Mutex<Link>,
}

impl std::fmt::Debug for NodeRecords {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NodeRecords")
            .field("slot", &self.slot)
            .finish_non_exhaustive()
    }
}

impl NodeRecords {
    /// Starts the node's session for `slot` and waits until it holds the lock.
    pub async fn open(nodes: &SshNodes, slot: Slot, operation: Uuid) -> Result<Self, Stopped> {
        let child = nodes
            .diagnosed_session(slot, NodeStep::RejoinSession(slot), operation)
            .map_err(stopped)?;
        Self::attach(child, slot, operation, EXIT_WAIT).await
    }

    /// The session over a started child, its stdio piped; `exit_wait`
    /// bounds the wait for its exit when it ends before `ready`.
    async fn attach(
        mut child: Child,
        slot: Slot,
        operation: Uuid,
        exit_wait: Duration,
    ) -> Result<Self, Stopped> {
        let (Some(stdout), Some(stdin)) = (child.stdout.take(), child.stdin.take()) else {
            return Err(Stopped::Retry(UNAVAILABLE));
        };
        let session = Session::new(child);
        Self::start(
            Box::new(stdout),
            Box::new(stdin),
            Some(session),
            slot,
            operation,
            exit_wait,
        )
        .await
    }

    /// The session over any transport (the ssh child, or a test pipe).
    pub async fn over(
        reader: Box<dyn AsyncRead + Send + Unpin>,
        writer: Writer,
        child: Option<Child>,
        slot: Slot,
        operation: Uuid,
    ) -> Result<Self, Stopped> {
        let session = child.map(Session::new);
        Self::start(reader, writer, session, slot, operation, EXIT_WAIT).await
    }

    async fn start(
        reader: Box<dyn AsyncRead + Send + Unpin>,
        writer: Writer,
        session: Option<Session>,
        slot: Slot,
        operation: Uuid,
        exit_wait: Duration,
    ) -> Result<Self, Stopped> {
        let mut reader = BufReader::new(reader);
        let ready = tokio::time::timeout(READY_TIMEOUT, read_frame::<Response>(&mut reader)).await;
        match ready {
            Ok(Ok(Some(Response::Ready {
                slot: ready_slot,
                operation: ready_operation,
            }))) if ready_slot == slot.as_str() && ready_operation == operation => {}
            Ok(Ok(Some(Response::Refused { code }))) if code == "host_record_busy" => {
                return Err(Stopped::Retry("host_record_busy"));
            }
            Ok(Ok(Some(_))) => return Err(Stopped::Closed("rejoin_session_refused")),
            // The stream ended before `ready`: the node refused or failed
            // before it held the lock, and its exit says which.
            Ok(Ok(None) | Err(FrameError::Lost)) => {
                return Err(match session {
                    Some(session) => ended(session, exit_wait).await,
                    None => Stopped::Retry(UNAVAILABLE),
                });
            }
            _ => return Err(Stopped::Retry(UNAVAILABLE)),
        }
        Ok(Self {
            slot,
            link: Mutex::new(Link {
                reader,
                writer,
                written: false,
                lost: false,
                _session: session,
            }),
        })
    }

    async fn exchange(&self, request: &Request) -> Result<Response, AllocatorError> {
        let mut link = self.link.lock().await;
        if link.lost {
            return Err(link.lost_error());
        }
        if matches!(request, Request::Replace { .. }) {
            // Once sent it may have landed, answer or not.
            link.written = true;
        }
        // Lost until a whole answer is back: a caller that drops this
        // future mid-frame leaves the stream at an unknown point, and the
        // next call must fail closed rather than read a stale answer
        // (review of S19d, F3).
        link.lost = true;
        let Link { reader, writer, .. } = &mut *link;
        let answer = tokio::time::timeout(REQUEST_TIMEOUT, async {
            write_frame(writer, request).await?;
            read_frame::<Response>(reader).await
        })
        .await;
        match answer {
            Ok(Ok(Some(response))) => {
                // A valid but out-of-order frame is a protocol failure.
                // Keep the link poisoned so no following frame is reused.
                if !matches!(
                    (request, &response),
                    (Request::Read, Response::Record { .. })
                        | (Request::Replace { .. }, Response::Replaced)
                        | (_, Response::Refused { .. })
                ) {
                    return Err(AllocatorError::Record("rejoin_session_unreadable"));
                }
                link.lost = false;
                Ok(response)
            }
            _ => Err(link.lost_error()),
        }
    }
}

/// The verdict of a session that ended before `ready`, from its exit and
/// the node's refusal line, both waited for at most `wait`. The session
/// is dropped on return: a child still running is killed, the drain ends.
async fn ended(mut session: Session, wait: Duration) -> Stopped {
    let deadline = Instant::now() + wait;
    let Ok(Ok(status)) = tokio::time::timeout_at(deadline, session.child.wait()).await else {
        return Stopped::Retry(UNAVAILABLE);
    };
    if let Some(drain) = session.stderr.as_mut() {
        // Whatever is still in the pipe; a process that inherited it and
        // keeps it open costs at most the rest of `wait`, and the head
        // read so far still counts.
        let _drained = tokio::time::timeout_at(deadline, &mut drain.task).await;
    }
    let Some(code) = status.code() else {
        // Killed by a signal: nothing is known about the node's verdict.
        return Stopped::Retry(UNAVAILABLE);
    };
    let stderr = session.stderr_head();
    match code {
        exit::REFUSED => Stopped::Closed(
            node_code(&stderr, &REFUSED_BEFORE_READY).unwrap_or("rejoin_session_refused"),
        ),
        exit::RETRY => {
            Stopped::Retry(node_code(&stderr, &RETRY_BEFORE_READY).unwrap_or("node_step_retry"))
        }
        // ssh's own exit: unreachable, a changed host key, or unproven.
        exit::SSH => answer(Some(code), b"", &stderr)
            .err()
            .map_or(Stopped::Closed("rejoin_session_refused"), stopped),
        _ => Stopped::Closed("rejoin_session_refused"),
    }
}

/// The host binary's refusal line (`host::main_entry`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefusalLine {
    event: String,
    code: String,
}

/// The node's code from its last refusal line on `stderr`, as the
/// allowlist's own static string; `None` for anything not on `allowed`.
fn node_code(stderr: &[u8], allowed: &[&'static str]) -> Option<&'static str> {
    let text = String::from_utf8_lossy(stderr);
    let line = text.lines().rev().find_map(|line| {
        serde_json::from_str::<RefusalLine>(line.trim())
            .ok()
            .filter(|line| line.event == "node_step_refused")
    })?;
    allowed.iter().copied().find(|code| *code == line.code)
}

impl HostRecords for NodeRecords {
    async fn read_record(&self) -> Result<Option<HostRecord>, AllocatorError> {
        match self.exchange(&Request::Read).await? {
            Response::Record { record: None } => Ok(None),
            Response::Record { record: Some(text) } => {
                let record = HostRecord::decode(text.as_bytes())?;
                if record.slot != self.slot {
                    return Err(AllocatorError::Record("host_record_of_another_slot"));
                }
                Ok(Some(record))
            }
            Response::Refused { code } => Err(refused(&code)),
            _ => Err(AllocatorError::Record("rejoin_session_unreadable")),
        }
    }

    async fn replace_record(&self, record: &HostRecord) -> Result<(), AllocatorError> {
        let text = String::from_utf8(record.encode())
            .map_err(|_| AllocatorError::Record("host_record_corrupt"))?;
        match self.exchange(&Request::Replace { record: text }).await? {
            Response::Replaced => Ok(()),
            Response::Refused { code } => Err(refused(&code)),
            _ => Err(AllocatorError::Record("rejoin_session_unreadable")),
        }
    }
}

/// The node's refusals, as static codes. A refusal is CLOSED (see
/// `From<AllocatorError> for Stopped`) except the two the node itself
/// classes transient, `writers_still_running` and `slot_change_busy`
/// (decision D1): the run is repeated with the same operation, nothing
/// changed on the node. Retiring an active record needs the node's own
/// proof that its writers are closed (review of S19d, F1), so three codes
/// name what to do:
/// * `writers_not_closed_by_operation`: no `rejoin.closed` of THIS
///   operation; run `stop-writers` with the rejoin's operation, then the
///   same rejoin again (`rejoin` sends it before the retire).
/// * `writers_still_running`: an application or the slot's journal-guard
///   still runs after the stop; repeat the same command (it stops them
///   again), and if it keeps coming back find what starts them.
/// * `host_lock_absent`: the node never ran `journal-init` for this slot
///   (root does not create `host.lock`); the slot is not initialised, so
///   no step of the rejoin applies until it is.
///
/// Anything else stays the generic `host_record_refused`.
fn refused(code: &str) -> AllocatorError {
    AllocatorError::Record(match code {
        "host_record_corrupt" => "host_record_corrupt",
        "host_record_io" => "host_record_io",
        "host_record_of_another_slot" => "host_record_of_another_slot",
        "active_record_kept" => "active_record_kept",
        "host_record_transition_refused" => "host_record_transition_refused",
        "rejoin_marker_unwritable" => "rejoin_marker_unwritable",
        "slot_change_busy" => "slot_change_busy",
        "writers_not_closed_by_operation" => "writers_not_closed_by_operation",
        "writers_still_running" => "writers_still_running",
        "host_lock_absent" => "host_lock_absent",
        _ => "host_record_refused",
    })
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use tokio::process::Child;
    use uuid::Uuid;

    use super::{LOST, NodeRecords, STDERR_HEAD, refused};
    use crate::fencing::Stopped;
    use crate::fencing::fake::writer;
    use crate::fencing::record_wire::{Request, Response, read_frame, write_frame};
    use crate::restore::core::allocator::AllocatorError;
    use crate::restore::core::host_record::{HostRecords as _, Slot, retire};

    /// A caller that gives up mid-exchange leaves the stream at an unknown
    /// point: the late answer is never taken for the next call's (F3).
    #[tokio::test]
    async fn a_dropped_exchange_fails_every_later_call_closed() {
        let operation = Uuid::from_u128(0x77);
        let (operator, mut node) = tokio::io::duplex(4096);
        let (read, write) = tokio::io::split(operator);
        let ready = Response::Ready {
            slot: Slot::A.as_str().to_owned(),
            operation,
        };
        write_frame(&mut node, &ready).await.expect("ready");
        let records = NodeRecords::over(Box::new(read), Box::new(write), None, Slot::A, operation)
            .await
            .expect("session");

        let given_up = tokio::time::timeout(Duration::from_millis(50), records.read_record()).await;
        assert!(given_up.is_err(), "the node never answered in time");
        let late = Response::Record { record: None };
        write_frame(&mut node, &late).await.expect("late answer");
        assert_eq!(
            records.read_record().await,
            Err(AllocatorError::Record(LOST))
        );
    }

    #[tokio::test]
    async fn a_wrong_response_cannot_shift_the_session_by_one_frame() {
        let operation = Uuid::from_u128(0x77);
        let (operator, mut node) = tokio::io::duplex(4096);
        let (read, write) = tokio::io::split(operator);
        for frame in [
            Response::Ready {
                slot: Slot::A.as_str().to_owned(),
                operation,
            },
            Response::Replaced,
            Response::Record { record: None },
        ] {
            write_frame(&mut node, &frame).await.expect("answer");
        }
        let records = NodeRecords::over(Box::new(read), Box::new(write), None, Slot::A, operation)
            .await
            .expect("session");
        assert_eq!(
            records.read_record().await,
            Err(AllocatorError::Record("rejoin_session_unreadable"))
        );
        assert_eq!(
            records.read_record().await,
            Err(AllocatorError::Record(LOST))
        );
    }

    /// The node's refusals of the retire reach the operator as their own
    /// codes; an unknown code fails closed as the generic refusal (review
    /// of S19d, F1). The node's transient ones are retried with the same
    /// operation, the others close the run (decision D1).
    #[tokio::test]
    async fn the_retire_refusals_keep_their_own_codes() {
        for code in ["writers_not_closed_by_operation", "host_lock_absent"] {
            assert_eq!(refused(code), AllocatorError::Record(code), "{code}");
            assert_eq!(
                Stopped::from(refused(code)),
                Stopped::Closed(code),
                "{code}: no automatic retry"
            );
        }
        for code in ["writers_still_running", "slot_change_busy"] {
            assert_eq!(refused(code), AllocatorError::Record(code), "{code}");
            assert_eq!(
                Stopped::from(refused(code)),
                Stopped::Retry(code),
                "{code}: the node classes it transient"
            );
        }
        for unknown in ["writers_gone", "", "host_record_busy"] {
            assert_eq!(
                refused(unknown),
                AllocatorError::Record("host_record_refused"),
                "{unknown}"
            );
        }
    }

    /// Over the wire: a replace the node refuses for its writers surfaces
    /// the node's code, not `host_record_refused`.
    #[tokio::test]
    async fn a_replace_refused_for_its_writers_names_the_code() {
        let operation = Uuid::from_u128(0x77);
        let (operator, node) = tokio::io::duplex(8192);
        let (read, write) = tokio::io::split(operator);
        let (node_read, mut node_write) = tokio::io::split(node);
        let ready = Response::Ready {
            slot: Slot::A.as_str().to_owned(),
            operation,
        };
        write_frame(&mut node_write, &ready).await.expect("ready");
        let records = NodeRecords::over(Box::new(read), Box::new(write), None, Slot::A, operation)
            .await
            .expect("session");
        let node = tokio::spawn(async move {
            let mut node_read = tokio::io::BufReader::new(node_read);
            let request = read_frame::<Request>(&mut node_read).await;
            let refusal = Response::Refused {
                code: "writers_still_running".to_owned(),
            };
            write_frame(&mut node_write, &refusal)
                .await
                .expect("refusal");
            request
        });
        let retired = retire(&writer(Slot::A, 10)).expect("retired");
        assert_eq!(
            records.replace_record(&retired).await,
            Err(AllocatorError::Record("writers_still_running"))
        );
        let request = node.await.expect("node").expect("request");
        assert!(
            matches!(request, Some(Request::Replace { .. })),
            "the node was asked to replace, not to read"
        );
    }

    /// A shell standing in for the ssh child of a session: prints
    /// `stderr` there, exits with `code`, never answers `ready`.
    fn refusing(stderr: &str, code: i32) -> Child {
        shell(&format!("printf '%s\\n' '{stderr}' >&2; exit {code}"))
    }

    fn shell(script: &str) -> Child {
        tokio::process::Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("sh")
    }

    fn line(code: &str) -> String {
        format!(r#"{{"event":"node_step_refused","code":"{code}"}}"#)
    }

    const WAIT: Duration = Duration::from_millis(500);

    async fn attach(child: Child) -> Stopped {
        let operation = Uuid::from_u128(0x77);
        NodeRecords::attach(child, Slot::A, operation, WAIT)
            .await
            .map(drop)
            .expect_err("no session")
    }

    /// Review of the rejoin operator side, F1: a node refusing before
    /// `ready` names its code, through the allowlist only.
    #[tokio::test]
    async fn a_session_refused_before_ready_names_the_nodes_code() {
        for code in [
            "host_lock_absent",
            "host_lock_not_a_file",
            "slot_not_on_this_node",
            "node_slot_unknown",
            "host_state_dir_untrusted",
        ] {
            assert_eq!(
                attach(refusing(&line(code), 65)).await,
                Stopped::Closed(code),
                "{code}"
            );
        }
        for code in ["slot_change_busy", "rejoin_marker_busy", "host_record_io"] {
            assert_eq!(
                attach(refusing(&line(code), 75)).await,
                Stopped::Retry(code),
                "{code}"
            );
        }
        // A noisy ssh before the node's line changes nothing.
        let noisy = format!("Warning: something\n{}", line("host_lock_absent"));
        assert_eq!(
            attach(refusing(&noisy, 65)).await,
            Stopped::Closed("host_lock_absent")
        );
    }

    /// Nothing the node prints is echoed: an unknown or malformed code is
    /// the generic verdict of its exit.
    #[tokio::test]
    async fn an_unknown_code_or_exit_is_never_echoed() {
        for stderr in [
            line("rm -rf"),
            line("writers_still_running"),
            r#"{"event":"node_step_refused","code":"host_lock_absent","extra":1}"#.to_owned(),
            r#"{"event":"other","code":"host_lock_absent"}"#.to_owned(),
            "host_lock_absent".to_owned(),
            String::new(),
        ] {
            assert_eq!(
                attach(refusing(&stderr, 65)).await,
                Stopped::Closed("rejoin_session_refused"),
                "{stderr}"
            );
        }
        assert_eq!(
            attach(refusing(&line("host_lock_absent"), 75)).await,
            Stopped::Retry("node_step_retry"),
            "a refusal code is not a retry code"
        );
        for code in [0, 64, 70, 1] {
            assert_eq!(
                attach(refusing(&line("host_lock_absent"), code)).await,
                Stopped::Closed("rejoin_session_refused"),
                "exit {code}"
            );
        }
    }

    /// ssh's own 255 keeps the channel's mapping.
    #[tokio::test]
    async fn an_ssh_failure_before_ready_keeps_the_channel_mapping() {
        assert_eq!(
            attach(refusing(
                "ssh: connect to host 192.0.2.10 port 22: timed out",
                255
            ))
            .await,
            Stopped::Retry("node_unreachable")
        );
        assert_eq!(
            attach(refusing("Host key verification failed.", 255)).await,
            Stopped::Closed("node_host_key_changed")
        );
        assert_eq!(
            attach(refusing("Permission denied (publickey).", 255)).await,
            Stopped::Closed("ssh_connection_unproven")
        );
    }

    /// The wait is bounded: a child that closed its stdout but never exits,
    /// one killed by a signal, and one whose stderr outlives it.
    #[tokio::test]
    async fn the_end_of_a_session_is_waited_for_within_its_bound() {
        let started = Instant::now();
        assert_eq!(
            attach(shell("exec 1>&-; exec sleep 30")).await,
            Stopped::Retry("rejoin_session_unavailable"),
            "no exit status"
        );
        assert_eq!(
            attach(shell("kill -KILL $$")).await,
            Stopped::Retry("rejoin_session_unavailable"),
            "killed"
        );
        // A process that inherited stderr keeps it open after the exit;
        // the head read so far still names the code.
        let inherited = format!(
            "sleep 2 >/dev/null & printf '%s\\n' '{}' >&2; exit 65",
            line("host_lock_absent")
        );
        assert_eq!(
            attach(shell(&inherited)).await,
            Stopped::Closed("host_lock_absent")
        );
        // About three waits; the bound only has to stay far below the
        // child's 30 s sleep and the 60 s `ready` timeout, so a loaded
        // machine does not flake.
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "{:?}",
            started.elapsed()
        );
    }

    /// A long stderr is drained past its head and never blocks the child;
    /// a code beyond the head is not read.
    #[tokio::test]
    async fn a_long_stderr_is_capped_and_drained() {
        let flood = format!(
            "head -c {} /dev/zero >&2; printf '%s\\n' '{}' >&2; exit 65",
            STDERR_HEAD * 64,
            line("host_lock_absent")
        );
        assert_eq!(
            attach(shell(&flood)).await,
            Stopped::Closed("rejoin_session_refused")
        );
    }
}
