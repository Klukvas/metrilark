//! The grammar of a node step, shared by the operator side
//! ([`super::node::SshNodes`]) and the host binary (`metrilark-host`,
//! [`crate::host`]): one line of fixed words, built from a [`NodeStep`] and
//! parsed back into exactly that step. Decision 2026-12-18 (5): the node
//! reaches the host binary only through the operator key's forced command,
//! which parses `SSH_ORIGINAL_COMMAND` with [`NodeStep::parse`] and refuses
//! anything else — no shell, no path, no free argument.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::restore::core::host_record::Slot;

/// The host binary on every node, installed with the other host binaries.
pub const HOST_BINARY: &str = "/usr/local/lib/metrilark/bin/metrilark-host";
/// The forced command of the operator's node key (`authorized_keys`
/// `restrict,command="…",from="<operator>"`).
pub const FORCED_COMMAND: &str = "/usr/local/lib/metrilark/bin/metrilark-host --ssh";
/// The longest step line; anything longer is refused unread.
pub const MAX_STEP_LINE: usize = 160;

/// Exit codes of the host binary. It never exits 255: ssh reserves that
/// for "the node did not answer".
pub mod exit {
    pub const OK: i32 = 0;
    /// The line is not a step (EX_USAGE).
    pub const USAGE: i32 = 64;
    /// The node's own state forbids the step (EX_DATAERR).
    pub const REFUSED: i32 = 65;
    /// A fault of the host binary itself (EX_SOFTWARE).
    pub const FAULT: i32 = 70;
    /// The step may succeed when run again (EX_TEMPFAIL).
    pub const RETRY: i32 = 75;
    /// ssh's own exit when the node did not answer; never the host's.
    pub const SSH: i32 = 255;
}

/// The only things the operator may ask a node to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeStep {
    /// ADR-0001 §4 step 1: the API and ingestion stop serving; the worker
    /// (day builder, deletion, retention) and the salt rotator stop. The
    /// slot names the node addressed (decision D4): a node that carries
    /// another slot refuses before it stops anything.
    CloseServices(Slot),
    /// Step 11: ingestion on the local primary.
    OpenIngest,
    /// Step 11: the salt rotator.
    StartSaltRotator,
    /// Step 11a: the cabinet API, its cache dropped.
    OpenApi,
    /// Stop every application on the node that writes to the journal; the
    /// slot is checked like `CloseServices`'s.
    StopWriters(Slot),
    /// The pools live in the stopped applications: proves none still runs.
    ClosePools,
    /// Writer sessions on the node's journal; one decimal number.
    WriterSessions,
    /// Destroy the slot's PGDATA and host record.
    Wipe(Slot),
    /// `pg_basebackup` of the writer on `source` into the wiped slot; one
    /// JSON line of the rebuilt volume.
    Basebackup { slot: Slot, source: Slot },
    /// Holds the slot's host record lock for a whole rejoin and serves its
    /// reads and replaces over stdin/stdout ([`super::record_wire`]).
    RejoinSession(Slot),
    /// A single step-9 job in the isolated test environment.
    RecoverySession(Slot),
    /// A read-only original certificate query before any slot reservation.
    RecoveryProbe(Slot),
    /// Read-only, nonce-bound journal and service check on a test node.
    RecoveryQuiet(Slot),
    /// Reserved for the isolated two-node choice drill. The installed
    /// host refuses this command until service registration is proven.
    RecoveryChoice(Slot),
    /// ADR-0001 §4 step 4 on the candidate: `pg_ctl promote` of the slot's
    /// journal and of the node's control-pg, status first (decision D8).
    Promote(Slot),
    /// Read-only: the slot's cluster as its control file and newest
    /// timeline history file say; one [`ClusterAnswer`] line.
    ClusterStatus(Slot),
    /// Read-only: the slot's host record; one [`RecordAnswer`] line.
    HostRecord(Slot),
}

impl NodeStep {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::CloseServices(_) => "close-services",
            Self::OpenIngest => "open-ingest",
            Self::StartSaltRotator => "start-salt-rotator",
            Self::OpenApi => "open-api",
            Self::StopWriters(_) => "stop-writers",
            Self::ClosePools => "close-pools",
            Self::WriterSessions => "writer-sessions",
            Self::Wipe(_) => "wipe-slot",
            Self::Basebackup { .. } => "basebackup",
            Self::RejoinSession(_) => "rejoin-session",
            Self::RecoverySession(_) => "recovery-session",
            Self::RecoveryProbe(_) => "recovery-probe",
            Self::RecoveryQuiet(_) => "recovery-quiet",
            Self::RecoveryChoice(_) => "recovery-choice",
            Self::Promote(_) => "promote",
            Self::ClusterStatus(_) => "cluster-status",
            Self::HostRecord(_) => "host-record",
        }
    }

    /// How long the operator waits for the step's answer. The rejoin
    /// session has its own bound on the node ([`SESSION_LIMIT`]).
    pub const fn deadline(self) -> Duration {
        match self {
            Self::WriterSessions
            | Self::RecoveryProbe(_)
            | Self::RecoveryQuiet(_)
            | Self::ClusterStatus(_)
            | Self::HostRecord(_) => Duration::from_secs(60),
            Self::Promote(_) => Duration::from_secs(5 * 60),
            Self::RecoveryChoice(_) => Duration::from_secs(60),
            Self::Wipe(_) => Duration::from_secs(15 * 60),
            Self::Basebackup { .. } => Duration::from_secs(3 * 60 * 60),
            Self::RejoinSession(_) => SESSION_LIMIT,
            // The node keeps 10 minutes of it for the answer; the rest
            // must outlast the request read and the actor's own 80-minute
            // limit (`sink_actor::SESSION_LIMIT`), or the node would stop
            // a run the actor still counts as live.
            Self::RecoverySession(_) => Duration::from_secs(95 * 60),
            _ => Duration::from_secs(2 * 60),
        }
    }

    /// The step line, built from the step alone.
    pub fn line(self, operation: Uuid) -> String {
        let name = self.name();
        let operation = operation.hyphenated();
        match self {
            Self::CloseServices(slot)
            | Self::StopWriters(slot)
            | Self::Promote(slot)
            | Self::ClusterStatus(slot)
            | Self::HostRecord(slot)
            | Self::Wipe(slot)
            | Self::RejoinSession(slot)
            | Self::RecoverySession(slot)
            | Self::RecoveryProbe(slot)
            | Self::RecoveryChoice(slot)
            | Self::RecoveryQuiet(slot) => {
                format!("{name} --slot {} --operation {operation}", slot.as_str())
            }
            Self::Basebackup { slot, source } => format!(
                "{name} --slot {} --source {} --operation {operation}",
                slot.as_str(),
                source.as_str()
            ),
            _ => format!("{name} --operation {operation}"),
        }
    }

    /// Exactly the lines [`Self::line`] builds; anything else is refused.
    pub fn parse(line: &str) -> Result<(Self, Uuid), &'static str> {
        if line.len() > MAX_STEP_LINE {
            return Err("step_line_too_long");
        }
        let words: Vec<&str> = line.split(' ').collect();
        let (step, rest) = match words.as_slice() {
            [name, "--slot", slot, "--source", source, rest @ ..] if *name == "basebackup" => {
                let (slot, source) = (parse_slot(slot)?, parse_slot(source)?);
                if slot == source {
                    return Err("step_source_is_the_slot");
                }
                (Self::Basebackup { slot, source }, rest)
            }
            [name, "--slot", slot, rest @ ..] => {
                let step = slotted(name).ok_or("step_unknown")?;
                (step(parse_slot(slot)?), rest)
            }
            // The form without a slot that these two had before D4: an
            // old operator's line, refused before anything stops.
            ["close-services" | "stop-writers", "--operation", _] => {
                return Err("step_slot_missing");
            }
            [name, rest @ ..] => (simple(name)?, rest),
            [] => return Err("step_unknown"),
        };
        match rest {
            ["--operation", operation] => Ok((step, parse_operation(operation)?)),
            _ => Err("step_arguments_invalid"),
        }
    }
}

/// The answer line of `cluster-status`: the slot's journal as its control
/// file (`pg_controldata`) and newest timeline history file say, and
/// whether the node's control-pg is still a standby. `peer_service` is the
/// slot's service account, named only when PGDATA belongs to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterAnswer {
    pub step: String,
    pub slot: String,
    pub operation: Uuid,
    pub peer_service: String,
    pub system_identifier: u64,
    pub in_recovery: bool,
    pub timeline: u32,
    /// The switch point of the newest history file, `X/Y` hexadecimal.
    pub fork_lsn: Option<String>,
    pub control_plane_in_recovery: bool,
}

/// The answer line of `host-record`: the slot's record as
/// `HostRecord::encode` writes it, or `None` when the slot has none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordAnswer {
    pub step: String,
    pub slot: String,
    pub operation: Uuid,
    pub record: Option<String>,
}

/// How long a rejoin session may hold the record lock: the whole rejoin,
/// wipe and base backup included.
pub const SESSION_LIMIT: Duration = Duration::from_secs(4 * 60 * 60);

/// The steps that name exactly one slot (`basebackup` names two).
fn slotted(name: &str) -> Option<fn(Slot) -> NodeStep> {
    Some(match name {
        "close-services" => NodeStep::CloseServices,
        "stop-writers" => NodeStep::StopWriters,
        "wipe-slot" => NodeStep::Wipe,
        "rejoin-session" => NodeStep::RejoinSession,
        "recovery-session" => NodeStep::RecoverySession,
        "recovery-probe" => NodeStep::RecoveryProbe,
        "recovery-choice" => NodeStep::RecoveryChoice,
        "recovery-quiet" => NodeStep::RecoveryQuiet,
        "promote" => NodeStep::Promote,
        "cluster-status" => NodeStep::ClusterStatus,
        "host-record" => NodeStep::HostRecord,
        _ => return None,
    })
}

fn simple(name: &str) -> Result<NodeStep, &'static str> {
    Ok(match name {
        "open-ingest" => NodeStep::OpenIngest,
        "start-salt-rotator" => NodeStep::StartSaltRotator,
        "open-api" => NodeStep::OpenApi,
        "close-pools" => NodeStep::ClosePools,
        "writer-sessions" => NodeStep::WriterSessions,
        _ => return Err("step_unknown"),
    })
}

fn parse_slot(text: &str) -> Result<Slot, &'static str> {
    Slot::parse(text).ok_or("step_slot_invalid")
}

/// A canonical (lower-case, hyphenated), non-nil UUID.
pub fn parse_operation(text: &str) -> Result<Uuid, &'static str> {
    let operation = Uuid::try_parse(text).map_err(|_| "step_operation_invalid")?;
    if operation.is_nil() || operation.hyphenated().to_string() != text {
        return Err("step_operation_invalid");
    }
    Ok(operation)
}

#[cfg(test)]
mod tests {
    use super::{MAX_STEP_LINE, NodeStep, Slot};
    use uuid::Uuid;

    const OPERATION: Uuid = Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);

    fn every_step() -> Vec<NodeStep> {
        let mut steps = vec![
            NodeStep::OpenIngest,
            NodeStep::StartSaltRotator,
            NodeStep::OpenApi,
            NodeStep::ClosePools,
            NodeStep::WriterSessions,
        ];
        for (slot, source) in [(Slot::A, Slot::B), (Slot::B, Slot::A)] {
            steps.push(NodeStep::CloseServices(slot));
            steps.push(NodeStep::StopWriters(slot));
            steps.push(NodeStep::Promote(slot));
            steps.push(NodeStep::ClusterStatus(slot));
            steps.push(NodeStep::HostRecord(slot));
            steps.push(NodeStep::Wipe(slot));
            steps.push(NodeStep::RejoinSession(slot));
            steps.push(NodeStep::RecoverySession(slot));
            steps.push(NodeStep::RecoveryProbe(slot));
            steps.push(NodeStep::RecoveryQuiet(slot));
            steps.push(NodeStep::RecoveryChoice(slot));
            steps.push(NodeStep::Basebackup { slot, source });
        }
        steps
    }

    #[test]
    fn every_step_line_parses_back_into_the_same_step() {
        for step in every_step() {
            let line = step.line(OPERATION);
            assert!(line.len() <= MAX_STEP_LINE, "{line}");
            assert_eq!(NodeStep::parse(&line), Ok((step, OPERATION)), "{line}");
        }
        assert_eq!(
            NodeStep::Basebackup {
                slot: Slot::B,
                source: Slot::A
            }
            .line(OPERATION),
            "basebackup --slot slot_b --source slot_a \
             --operation 01234567-89ab-cdef-0123-456789abcdef"
        );
    }

    #[test]
    fn anything_but_a_step_line_is_refused() {
        let operation = "01234567-89ab-cdef-0123-456789abcdef";
        for line in [
            String::new(),
            format!("wipe-slot --operation {operation}"),
            format!("wipe-slot --slot slot_c --operation {operation}"),
            format!("wipe-slot  --slot slot_a --operation {operation}"),
            format!("wipe-slot\t--slot slot_a --operation {operation}"),
            format!("wipe-slot --slot slot_a --operation {operation} "),
            format!("wipe-slot --slot slot_a --operation {operation};id"),
            format!("wipe-slot --slot slot_a --operation {operation} --force"),
            format!("basebackup --slot slot_a --source slot_a --operation {operation}"),
            format!("basebackup --slot slot_a --operation {operation}"),
            format!("close-pools --slot slot_a --operation {operation}"),
            format!("writer-sessions --slot slot_a --operation {operation}"),
            format!("open-api --slot slot_a --operation {operation}"),
            format!("promote --operation {operation}"),
            format!("promote --slot slot_c --operation {operation}"),
            format!("promote --slot slot_a --source slot_b --operation {operation}"),
            format!("cluster-status --operation {operation}"),
            format!("cluster-status --slot slot_a --slot slot_b --operation {operation}"),
            format!("host-record --slot SLOT_A --operation {operation}"),
            format!("host-record --slot slot_a --operation {operation} --path /etc"),
            format!("stop-writers --slot  slot_a --operation {operation}"),
            format!("stop-writers --operation {operation} --slot slot_a"),
            format!("/bin/sh -c id --operation {operation}"),
            format!("close-services --operation {}", operation.to_uppercase()),
            format!("close-services --operation {}", operation.replace('-', "")),
            format!("close-services --operation {}", Uuid::nil()),
            format!("close-services --operation {operation}{}", " ".repeat(200)),
            "close-services".to_owned(),
        ] {
            assert!(NodeStep::parse(&line).is_err(), "{line:?}");
        }
    }

    /// D4 in both directions: a node of this version names the old
    /// operator's slotless line a missing slot (usage, nothing stopped);
    /// the new line, sent to a node of the old grammar (no `--slot` for
    /// these two), is one that grammar refused with `step_arguments_invalid`.
    #[test]
    fn the_stop_steps_need_their_slot_in_both_directions() {
        let operation = "01234567-89ab-cdef-0123-456789abcdef";
        for name in ["close-services", "stop-writers"] {
            assert_eq!(
                NodeStep::parse(&format!("{name} --operation {operation}")),
                Err("step_slot_missing"),
                "{name}"
            );
            let new = format!("{name} --slot slot_b --operation {operation}");
            assert!(NodeStep::parse(&new).is_ok());
            assert_eq!(old_grammar(&new), Err("step_arguments_invalid"), "{name}");
        }
        assert_eq!(
            NodeStep::StopWriters(Slot::B).line(OPERATION),
            "stop-writers --slot slot_b --operation 01234567-89ab-cdef-0123-456789abcdef"
        );
    }

    /// The parse of a slotless one-word step before D4, kept here to pin
    /// what an old node answers to the new line.
    fn old_grammar(line: &str) -> Result<(), &'static str> {
        match line.split(' ').collect::<Vec<_>>().as_slice() {
            ["close-services" | "stop-writers", "--operation", _] => Ok(()),
            ["close-services" | "stop-writers", ..] => Err("step_arguments_invalid"),
            _ => Err("step_unknown"),
        }
    }

    #[test]
    fn the_new_steps_have_their_own_deadlines() {
        use std::time::Duration;
        assert_eq!(
            NodeStep::Promote(Slot::A).deadline(),
            Duration::from_secs(300)
        );
        for step in [
            NodeStep::ClusterStatus(Slot::A),
            NodeStep::HostRecord(Slot::B),
        ] {
            assert_eq!(step.deadline(), Duration::from_secs(60), "{step:?}");
        }
    }
}
