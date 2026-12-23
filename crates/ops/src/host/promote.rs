//! `promote` and `cluster-status` (4-08 P3a, decisions D8 and the plan's
//! package B): ADR-0001 §4 step 4 on the candidate node, and the read the
//! operator's local actor takes before and after it.
//!
//! `promote` checks, in this order and before anything runs: the slot is
//! this node's; no other slot change is in flight (the slot-change lock is
//! taken, never waited for, and held to the end); a rejoin session of this
//! operation holds `host.lock` (tested, not taken); the record is
//! `consuming` for this operation on this slot; `rejoin.closed` names this
//! operation; no writer of the slot is in any state but closed; the slot's
//! journal runs. Then status first: a cluster already out of recovery is
//! not promoted again, so a rerun after a crash at any point finishes what
//! is left and answers the same done line. Only two fixed commands run,
//! through the node's Compose wrapper: `pg_controldata` and
//! `pg_ctl promote -w`, each for the slot's journal, then for control-pg.
//!
//! `cluster-status` takes no lock and changes nothing: it accepts any
//! operation, like `writer-sessions`.

use uuid::Uuid;

use super::HostError;
use super::handles::{Directory, HandleError};
use super::node::{CLOSED, Node};
use super::services::{Cluster, Services, journal};
use super::steps::writers;
use crate::fencing::node_step::{ClusterAnswer, NodeStep};
use crate::restore::core::host_record::{Slot, State};
use crate::restore::core::promote_actor::Pgdata;

/// The longest timeline history file read; one line per earlier timeline.
const MAX_HISTORY: usize = 64 * 1024;

/// What a step needs of one cluster's `pg_controldata` listing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ControlData {
    pub system_identifier: u64,
    pub in_recovery: bool,
    pub timeline: u32,
}

impl ControlData {
    /// The listing of `pg_controldata` in the C locale. A cluster state
    /// other than a standby's or a primary's (crash recovery, a shutdown
    /// in progress, a state this program does not know) is unreadable.
    pub(super) fn parse(listing: &str) -> Result<Self, HostError> {
        let unreadable = HostError::Retry("control_file_unreadable");
        let field = |name: &str| {
            let mut values = listing
                .lines()
                .filter_map(|line| line.strip_prefix(name))
                .filter_map(|rest| rest.strip_prefix(':'))
                .map(str::trim);
            match (values.next(), values.next()) {
                (Some(value), None) => Ok(value),
                _ => Err(unreadable),
            }
        };
        let in_recovery = match field("Database cluster state")? {
            "in archive recovery" | "shut down in recovery" => true,
            "in production" | "shut down" => false,
            _ => return Err(unreadable),
        };
        let number = |name: &str| field(name).and_then(|text| decimal(text).ok_or(unreadable));
        Ok(Self {
            system_identifier: number("Database system identifier")?,
            in_recovery,
            timeline: u32::try_from(number("Latest checkpoint's TimeLineID")?)
                .map_err(|_| unreadable)?,
        })
    }
}

/// Plain decimal digits only: no sign, no space, no leading zero.
fn decimal(text: &str) -> Option<u64> {
    let canonical = !text.is_empty()
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'));
    canonical.then(|| text.parse().ok()).flatten()
}

/// The checks before `promote` may run a command, in the module's order.
/// The returned lock is held until the step ends.
fn checked(
    node: &Node,
    services: &mut impl Services,
    slot: Slot,
    operation: Uuid,
) -> Result<super::node::SlotChange, HostError> {
    node.own(slot)?;
    let change = node.changing_slot()?;
    node.session_held_by(operation)?;
    let consuming = node.record()?.is_some_and(|record| {
        record.slot == node.slot
            && record.state == State::Consuming
            && record.operation == Some(operation)
    });
    if !consuming {
        return Err(HostError::Refused("node_not_consuming_for_operation"));
    }
    if node.marker(CLOSED)? != Some(operation) {
        return Err(HostError::Refused("writers_not_closed_by_operation"));
    }
    let unclosed = services.unclosed()?;
    if writers(slot).iter().any(|writer| unclosed.contains(writer)) {
        return Err(HostError::Retry("writers_still_running"));
    }
    if !services.running()?.contains(&journal(slot)) {
        return Err(HostError::Retry("journal_not_running"));
    }
    Ok(change)
}

/// ADR-0001 §4 step 4 on this node, status first (D8).
pub(super) fn promote(
    node: &Node,
    services: &mut impl Services,
    slot: Slot,
    operation: Uuid,
) -> Result<(), HostError> {
    let _change = checked(node, services, slot, operation)?;
    promote_once(services, Cluster::Journal(slot), "journal_not_promoted")?;
    if !services
        .running()?
        .iter()
        .any(|service| *service == Cluster::Control.service())
    {
        return Err(HostError::Retry("control_plane_not_running"));
    }
    promote_once(services, Cluster::Control, "control_plane_not_promoted")
}

/// `cluster` promoted unless its control file already says it is out of
/// recovery; afterwards the control file must say so, or the step is a
/// retry (`pg_ctl -w` returned before the file was written).
fn promote_once(
    services: &mut impl Services,
    cluster: Cluster,
    unconfirmed: &'static str,
) -> Result<(), HostError> {
    if !ControlData::parse(&services.control_data(cluster)?)?.in_recovery {
        return Ok(());
    }
    services.promote(cluster)?;
    if ControlData::parse(&services.control_data(cluster)?)?.in_recovery {
        return Err(HostError::Retry(unconfirmed));
    }
    Ok(())
}

/// `cluster-status`: one [`ClusterAnswer`] line, read-only.
pub(super) fn status(
    node: &Node,
    services: &mut impl Services,
    slot: Slot,
    operation: Uuid,
) -> Result<String, HostError> {
    node.own(slot)?;
    // PGDATA must be the slot account's before its service is named.
    let pgdata = node.pgdata_dir()?;
    let journal = ControlData::parse(&services.control_data(Cluster::Journal(slot))?)?;
    let fork_lsn = newest_switch(&pgdata)?;
    let control = ControlData::parse(&services.control_data(Cluster::Control)?)?;
    let answer = ClusterAnswer {
        step: NodeStep::ClusterStatus(slot).name().to_owned(),
        slot: slot.as_str().to_owned(),
        operation,
        peer_service: Pgdata::of(slot).service().to_owned(),
        system_identifier: journal.system_identifier,
        in_recovery: journal.in_recovery,
        // The control file names the newest timeline only after the first
        // checkpoint on it; the history file names it at once.
        timeline: journal
            .timeline
            .max(fork_lsn.as_ref().map_or(0, |(tli, _)| *tli)),
        fork_lsn: fork_lsn.map(|(_, lsn)| lsn),
        control_plane_in_recovery: control.in_recovery,
    };
    serde_json::to_string(&answer).map_err(|_| HostError::Fault("cluster_answer_unwritable"))
}

/// The newest timeline history file in `pg_wal` (`XXXXXXXX.history`, upper
/// hexadecimal): its timeline and the switch point of its last line, the
/// fork that started it. `None` on the first timeline.
fn newest_switch(pgdata: &Directory) -> Result<Option<(u32, String)>, HostError> {
    let unreadable = HostError::Retry("control_file_unreadable");
    let wal = pgdata
        .child("pg_wal", pgdata_owner(pgdata)?)
        .map_err(pgdata_error)?;
    let newest = wal
        .file_names()
        .map_err(pgdata_error)?
        .iter()
        .filter_map(|name| history_timeline(name))
        .max();
    let Some(timeline) = newest else {
        return Ok(None);
    };
    let bytes = wal
        .read_file(&format!("{timeline:08X}.history"), MAX_HISTORY)
        .map_err(pgdata_error)?
        .ok_or(unreadable)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| unreadable)?;
    let last = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .ok_or(unreadable)?;
    let switch = last.split('\t').nth(1).ok_or(unreadable)?;
    if !is_lsn(switch) {
        return Err(unreadable);
    }
    Ok(Some((timeline, switch.to_owned())))
}

/// `pg_wal` belongs to PGDATA's own account.
fn pgdata_owner(pgdata: &Directory) -> Result<u32, HostError> {
    pgdata.owner().map_err(pgdata_error)
}

fn history_timeline(name: &str) -> Option<u32> {
    let digits = name.strip_suffix(".history")?;
    let upper = digits.len() == 8
        && digits
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte));
    upper
        .then(|| u32::from_str_radix(digits, 16).ok())
        .flatten()
}

/// `X/Y`, each one to eight upper-case hexadecimal digits.
fn is_lsn(text: &str) -> bool {
    let part = |part: &str| {
        (1..=8).contains(&part.len())
            && part
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
    };
    text.split_once('/')
        .is_some_and(|(high, low)| part(high) && part(low))
}

fn pgdata_error(error: HandleError) -> HostError {
    match error {
        HandleError::Unsafe(_) => HostError::Refused("pgdata_untrusted"),
        HandleError::Io(_) => HostError::Retry("control_file_unreadable"),
    }
}
