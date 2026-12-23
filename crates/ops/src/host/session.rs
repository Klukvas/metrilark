//! `rejoin-session`: holds this slot's `host.lock` for one rejoin and
//! serves the operator's reads and replaces of `host.record` over
//! stdin/stdout ([`crate::fencing::record_wire`]). The session ends when
//! the operator closes it, when a frame is malformed, or at its deadline;
//! the lock goes with it.
//!
//! A replace is accepted only as a transition of the `host_record` module
//! computed from the current record (review of S19d, F2): none → eligible,
//! eligible → consuming → active, active → retired, and the exact retry of
//! each. The record of the active writer may only be retired, and the
//! retire is announced first in `rejoin.retired`, so the wipe can tell this
//! rejoin's retire from any other.
//!
//! The operator's word is not enough to retire an active record (review of
//! S19d, F1): a retired record lets `wipe-slot` run, so active → retired
//! needs the node's own proof that its writers are closed — `close-services`
//! or `stop-writers` of this same operation left `rejoin.closed`, and none
//! of the applications nor this slot's journal-guard is running now.
//!
//! The session never releases `host.lock` while a wipe of this slot is in
//! flight (F2): a dropped operator looks like a clean end of the stream,
//! so the end of the session first waits for the slot-change lock the wipe
//! holds until PGDATA is gone.

use tokio::io::{AsyncBufRead, AsyncWrite};
use tokio::time::Instant;
use uuid::Uuid;

use std::io::{ErrorKind, Write as _};

use super::HostError;
use super::node::{CLOSED, Node, RETIRED, SESSION};
use super::services::Services;
use super::steps::writers;
use crate::fencing::node_step::NodeStep;
use crate::fencing::record_wire::{Request, Response, read_frame, write_frame};
use crate::restore::core::host_record::{self, HostRecord, RecordError, RecordLock, Slot, State};

/// How long the end of a session waits for an in-flight wipe of this slot
/// to let go of the slot-change lock: the wipe's own deadline, after which
/// its forced command has ended or been given up.
pub const SETTLE_LIMIT: std::time::Duration = NodeStep::Wipe(Slot::A).deadline();

pub async fn serve(
    node: &Node,
    slot: Slot,
    operation: Uuid,
    services: &mut impl Services,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    deadline: Instant,
) -> Result<(), HostError> {
    serve_settled(
        node,
        slot,
        operation,
        services,
        (reader, writer),
        deadline,
        SETTLE_LIMIT,
    )
    .await
}

/// [`serve`] with the end's wait for the slot-change lock bounded by `settle`.
pub(super) async fn serve_settled(
    node: &Node,
    slot: Slot,
    operation: Uuid,
    services: &mut impl Services,
    (reader, writer): (
        &mut (impl AsyncBufRead + Unpin),
        &mut (impl AsyncWrite + Unpin),
    ),
    deadline: Instant,
    settle: std::time::Duration,
) -> Result<(), HostError> {
    node.own(slot)?;
    let lock = match node.store().lock() {
        Ok(lock) => lock,
        Err(RecordError::Busy) => {
            let busy = Response::Refused {
                code: "host_record_busy".to_owned(),
            };
            // Best effort: the refusal is also the exit code.
            let _ = tokio::time::timeout_at(deadline, write_frame(writer, &busy)).await;
            return Err(HostError::Retry("host_record_busy"));
        }
        Err(RecordError::Corrupt) => return Err(HostError::Refused("host_lock_not_a_file")),
        // journal-init creates the lock as the slot's account; root never does.
        Err(RecordError::Io(ErrorKind::NotFound)) => {
            return Err(HostError::Refused("host_lock_absent"));
        }
        Err(RecordError::Io(_)) => return Err(HostError::Retry("host_record_io")),
    };
    let _marker = node.start_session(operation)?;
    let served = exchange(node, &lock, operation, services, reader, writer, deadline).await;
    // Cleared first, so a wipe still stopping services refuses at its
    // re-check; one already destroying PGDATA is waited out (F2), at most
    // for SETTLE_LIMIT (B3).
    let cleared = node.clear_marker(SESSION);
    let settled = node.slot_settled(settle);
    if settled.is_err() {
        let line = serde_json::json!({
            "event": "rejoin_session_unsettled",
            "slot": node.slot.as_str(),
            "operation": operation,
            "waited_seconds": settle.as_secs(),
        });
        // stdout carries the frames; stderr is the log, best effort.
        let _ = writeln!(std::io::stderr(), "{line}");
    }
    drop(lock);
    served.and(cleared).and(settled.map(drop))
}

async fn exchange(
    node: &Node,
    lock: &RecordLock,
    operation: Uuid,
    services: &mut impl Services,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    deadline: Instant,
) -> Result<(), HostError> {
    let ready = Response::Ready {
        slot: node.slot.as_str().to_owned(),
        operation,
    };
    send(writer, &ready, deadline).await?;
    loop {
        let request = match tokio::time::timeout_at(deadline, read_frame::<Request>(reader)).await {
            Err(_) => return Err(HostError::Retry("rejoin_session_deadline")),
            Ok(Ok(None)) => return Ok(()),
            Ok(Ok(Some(request))) => request,
            Ok(Err(_)) => return Err(HostError::Refused("rejoin_session_malformed")),
        };
        // timeout_at may poll an already buffered request even when its
        // deadline has elapsed. Never mutate the record on borrowed time.
        if Instant::now() >= deadline {
            return Err(HostError::Retry("rejoin_session_deadline"));
        }
        let response = match request {
            Request::Read => read(lock),
            Request::Replace { record } => replace(node, lock, operation, services, &record),
        };
        send(writer, &response, deadline).await?;
    }
}

async fn send(
    writer: &mut (impl AsyncWrite + Unpin),
    response: &Response,
    deadline: Instant,
) -> Result<(), HostError> {
    match tokio::time::timeout_at(deadline, write_frame(writer, response)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(HostError::Retry("rejoin_session_lost")),
        Err(_) => Err(HostError::Retry("rejoin_session_deadline")),
    }
}

fn read(lock: &RecordLock) -> Response {
    match lock.read() {
        Ok(record) => Response::Record {
            record: record.map(|record| String::from_utf8_lossy(&record.encode()).into_owned()),
        },
        Err(error) => refused(record_code(error)),
    }
}

fn replace(
    node: &Node,
    lock: &RecordLock,
    operation: Uuid,
    services: &mut impl Services,
    text: &str,
) -> Response {
    let Ok(record) = HostRecord::decode(text.as_bytes()) else {
        return refused("host_record_corrupt");
    };
    if record.slot != node.slot {
        return refused("host_record_of_another_slot");
    }
    let Ok(_change) = node.changing_slot() else {
        return refused("slot_change_busy");
    };
    let current = match lock.read() {
        Ok(current) => current,
        Err(error) => return refused(record_code(error)),
    };
    if let Err(code) = transition(current.as_ref(), &record, operation) {
        return refused(code);
    }
    let retires_writer = current
        .as_ref()
        .is_some_and(|current| current.state == State::Active);
    if retires_writer
        && record.state == State::Retired
        && let Err(code) = writers_closed(node, services, operation)
    {
        return refused(code);
    }
    if record.state == State::Retired {
        // A later session cannot claim somebody else's retirement by
        // replaying the old record. Still fsync an exact retry in case
        // the first attempt failed between rename and directory fsync.
        if current.as_ref() == Some(&record) {
            if node.marker(RETIRED) != Ok(Some(operation)) {
                return refused("host_record_transition_refused");
            }
        } else if node.set_marker(RETIRED, operation).is_err() {
            return refused("rejoin_marker_unwritable");
        }
    }
    match lock.replace(&record) {
        Ok(()) => Response::Replaced,
        Err(error) => refused(record_code(error)),
    }
}

/// This node's own proof that its writers are closed for `operation` (F1).
fn writers_closed(
    node: &Node,
    services: &mut impl Services,
    operation: Uuid,
) -> Result<(), &'static str> {
    match node.marker(CLOSED) {
        Ok(Some(closed)) if closed == operation => {}
        Ok(_) => return Err("writers_not_closed_by_operation"),
        Err(error) => return Err(error.code()),
    }
    // Any state but exited or created is a writer not closed (B2).
    let unclosed = services.unclosed().map_err(HostError::code)?;
    if writers(node.slot)
        .iter()
        .any(|writer| unclosed.contains(writer))
    {
        return Err("writers_still_running");
    }
    Ok(())
}

/// `proposed` is what the `host_record` module makes of `current`, or refused.
fn transition(
    current: Option<&HostRecord>,
    proposed: &HostRecord,
    operation: Uuid,
) -> Result<(), &'static str> {
    const REFUSED: &str = "host_record_transition_refused";
    let Some(current) = current else {
        // A fresh volume's first record; its proof was read back by the
        // operator, the node checks the shape.
        return if proposed.state == State::Eligible {
            Ok(())
        } else {
            Err(REFUSED)
        };
    };
    // The operation of a consuming record is the operation that holds
    // this session. A retirement keeps the old writer's operation.
    let expected = match (current.state, proposed.state) {
        (State::Active | State::Retired, State::Retired) => host_record::retire(current),
        (State::Active | State::Consuming, State::Active) => {
            host_record::activate(current, operation, proposed.activation)
        }
        (State::Active, _) => return Err("active_record_kept"),
        (State::Eligible, State::Eligible) => Ok(current.clone()),
        (State::Eligible | State::Consuming, State::Consuming) => {
            host_record::consume(current, operation)
        }
        _ => return Err(REFUSED),
    };
    match expected {
        Ok(expected) if expected == *proposed => Ok(()),
        _ => Err(REFUSED),
    }
}

fn refused(code: &str) -> Response {
    Response::Refused {
        code: code.to_owned(),
    }
}

const fn record_code(error: RecordError) -> &'static str {
    match error {
        RecordError::Busy => "host_record_busy",
        RecordError::Corrupt => "host_record_corrupt",
        RecordError::Io(_) => "host_record_io",
    }
}
