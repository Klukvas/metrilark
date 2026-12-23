//! The one-shot node steps. Each checks the node's own state before it
//! acts and answers one JSON line (review of S19c, 3): a step names a
//! slot only to have it compared with the node's own, and the slot of the
//! active writer is never wiped or overwritten.

use serde_json::json;
use uuid::Uuid;

use super::node::{CLOSED, Node, RETIRED, WIPED};
use super::services::{APPLICATIONS, Services, guard, journal};
use super::{COMPOSE_MARGIN, HostError, promote};
use crate::fencing::node_step::{NodeStep, RecordAnswer};
use crate::restore::core::host_record::{Slot, State};

/// Runs every step but the session and the session count.
pub fn run(
    node: &Node,
    services: &mut impl Services,
    step: NodeStep,
    operation: Uuid,
) -> Result<String, HostError> {
    match step {
        // The node addressed must be the slot's (D4), before anything stops.
        NodeStep::CloseServices(slot) => {
            node.own(slot)?;
            stop(services, &APPLICATIONS.map(str::to_owned))?;
            node.set_marker(CLOSED, operation)?;
        }
        NodeStep::StopWriters(slot) => {
            node.own(slot)?;
            stop(services, &writers(node.slot))?;
            node.set_marker(CLOSED, operation)?;
        }
        NodeStep::ClosePools => {
            let running = services.running()?;
            if writers(node.slot)
                .iter()
                .any(|writer| running.contains(writer))
            {
                return Err(HostError::Retry("writers_still_running"));
            }
        }
        NodeStep::OpenIngest => open(node, services, operation, "ingest", false)?,
        NodeStep::StartSaltRotator => open(node, services, operation, "salt-rotator", false)?,
        // A recreated container starts with an empty cache.
        NodeStep::OpenApi => open(node, services, operation, "api", true)?,
        NodeStep::Wipe(slot) => wipe(node, services, slot, operation)?,
        NodeStep::Basebackup { slot, .. } => basebackup(node, slot, operation)?,
        NodeStep::RecoveryChoice(_) => return Err(HostError::Refused("ledger_choice_stand_only")),
        NodeStep::Promote(slot) => promote::promote(node, services, slot, operation)?,
        NodeStep::ClusterStatus(slot) => return promote::status(node, services, slot, operation),
        NodeStep::HostRecord(slot) => return host_record(node, slot, operation),
        NodeStep::WriterSessions
        | NodeStep::RejoinSession(_)
        | NodeStep::RecoverySession(_)
        | NodeStep::RecoveryQuiet(_)
        | NodeStep::RecoveryProbe(_) => {
            return Err(HostError::Fault("step_not_one_shot"));
        }
    }
    Ok(done(node, step, operation))
}

pub fn done(node: &Node, step: NodeStep, operation: Uuid) -> String {
    completion(node.slot, step, operation)
}

pub(super) fn completion(slot: Slot, step: NodeStep, operation: Uuid) -> String {
    json!({
        "step": step.name(),
        "slot": slot.as_str(),
        "operation": operation,
        "done": true,
    })
    .to_string()
}

/// Every login of the reserve's "SQL writers are not closed" list runs in
/// one of these.
pub(super) fn writers(slot: Slot) -> Vec<String> {
    let mut writers = APPLICATIONS.map(str::to_owned).to_vec();
    writers.push(guard(slot));
    writers
}

fn stop(services: &mut impl Services, wanted: &[String]) -> Result<(), HostError> {
    let present = services.present()?;
    let here: Vec<String> = wanted
        .iter()
        .filter(|service| present.contains(service))
        .cloned()
        .collect();
    services.stop(&here)
}

/// Step 11 opens services on the node whose slot is the active writer.
fn open(
    node: &Node,
    services: &mut impl Services,
    operation: Uuid,
    service: &str,
    recreate: bool,
) -> Result<(), HostError> {
    // Keep the promoted record stable through the service start. A late
    // step of a previous promotion of this slot has no authority here.
    let _change = node.changing_slot()?;
    let Some(record) = node
        .record()?
        .filter(|record| record.state == State::Active && record.slot == node.slot)
    else {
        return Err(HostError::Refused("node_not_active_writer"));
    };
    if record.operation != Some(operation) {
        return Err(HostError::Refused("node_promotion_mismatch"));
    }
    if !services.present()?.iter().any(|present| present == service) {
        return Err(HostError::Refused("service_absent"));
    }
    // An opened writer voids any earlier proof that this node is closed.
    node.clear_marker(CLOSED)?;
    services.start(service, recreate)
}

/// Only a slot this rejoin retired (or already began to wipe), under this
/// rejoin's live session, and never the active writer.
///
/// The node's own evidence must still say that this operation closed its
/// writers (review of the node program, B1): `rejoin.closed` is this
/// operation's (the retire already required it, and only an opening step,
/// which needs an active record, clears it), and no writer is in any state
/// but closed. After a crash and a reboot a restart policy may have
/// brought writers back while the record stays retired, and the operator's
/// rerun does not stop them again (it stops writers only while the record
/// is active), so the wipe stops what came back itself before it checks.
fn wipe(
    node: &Node,
    services: &mut impl Services,
    slot: Slot,
    operation: Uuid,
) -> Result<(), HostError> {
    // The destroy ends within the wipe's own budget, measured from here:
    // a session that ends after this point waits longer than that (item 3).
    let deadline = std::time::Instant::now()
        + NodeStep::Wipe(slot)
            .deadline()
            .saturating_sub(COMPOSE_MARGIN);
    node.own(slot)?;
    let _change = node.changing_slot()?;
    check_wipe(node, operation)?;
    closed_by(node, operation)?;
    node.set_marker(WIPED, operation)?;
    services.stop(&[guard(slot), journal(slot)])?;
    let back = unclosed_writers(services, slot)?;
    if !back.is_empty() {
        services.stop(&back)?;
    }
    if !unclosed_writers(services, slot)?.is_empty() {
        return Err(HostError::Retry("writers_still_running"));
    }
    if services.unclosed()?.contains(&journal(slot)) {
        return Err(HostError::Retry("journal_still_running"));
    }
    // The operator may have disconnected during the potentially long
    // service stop. Check again immediately before the destructive step.
    check_wipe(node, operation)?;
    closed_by(node, operation)?;
    node.destroy(deadline)
}

/// `host-record`: the slot's record, read without a lock like every
/// step's read, answered whole (it fits one answer line). Read-only, so
/// any operation may ask.
fn host_record(node: &Node, slot: Slot, operation: Uuid) -> Result<String, HostError> {
    node.own(slot)?;
    let record = node
        .record()?
        .map(|record| String::from_utf8(record.encode()))
        .transpose()
        .map_err(|_| HostError::Fault("host_record_unencodable"))?;
    let answer = RecordAnswer {
        step: NodeStep::HostRecord(slot).name().to_owned(),
        slot: slot.as_str().to_owned(),
        operation,
        record,
    };
    serde_json::to_string(&answer).map_err(|_| HostError::Fault("host_record_unencodable"))
}

/// `rejoin.closed` names `operation`; otherwise the same refusal as the
/// retire's.
fn closed_by(node: &Node, operation: Uuid) -> Result<(), HostError> {
    if node.marker(CLOSED)? == Some(operation) {
        Ok(())
    } else {
        Err(HostError::Refused("writers_not_closed_by_operation"))
    }
}

/// This slot's writers whose instance is in any state but closed.
fn unclosed_writers(services: &mut impl Services, slot: Slot) -> Result<Vec<String>, HostError> {
    let unclosed = services.unclosed()?;
    Ok(writers(slot)
        .into_iter()
        .filter(|writer| unclosed.contains(writer))
        .collect())
}

fn check_wipe(node: &Node, operation: Uuid) -> Result<(), HostError> {
    node.session_held_by(operation)?;
    match node.record()? {
        Some(record) if record.slot != node.slot => {
            Err(HostError::Refused("host_record_of_another_slot"))
        }
        Some(record) if record.state == State::Active => {
            Err(HostError::Refused("slot_is_active_writer"))
        }
        Some(record)
            if record.state == State::Retired && node.marker(RETIRED)? == Some(operation) =>
        {
            Ok(())
        }
        None if node.marker(WIPED)? == Some(operation) => Ok(()),
        _ => Err(HostError::Refused("slot_not_retired_by_operation")),
    }
}

/// Checked like the wipe; the copy itself needs a replication login that
/// does not exist yet (`replicator` is NOLOGIN, its secret and pg_hba line
/// wait for R-14), so it refuses after its checks.
fn basebackup(node: &Node, slot: Slot, operation: Uuid) -> Result<(), HostError> {
    node.own(slot)?;
    node.session_held_by(operation)?;
    let record = node.record()?;
    if record.is_some() || node.marker(WIPED)? != Some(operation) {
        return Err(HostError::Refused("slot_not_wiped_by_operation"));
    }
    if !node.pgdata_is_empty()? {
        return Err(HostError::Refused("pgdata_not_empty"));
    }
    Err(HostError::Refused("replication_login_missing"))
}
