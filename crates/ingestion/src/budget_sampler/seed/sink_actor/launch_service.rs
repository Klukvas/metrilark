//! Reverse authentication: each service receives the actor's PID and
//! account on a fresh connection to its own root supervisor. A substituted
//! actor cannot solicit a snapshot even when it knows the operation ID.
use super::{
    Authorized, Binding, Closed, HANDSHAKE, Phase, Request, child_pid, parent, pid, send, single,
};
use crate::actor_socket::WORKER_UID;
use serde::{Deserialize, Serialize};
use std::process::Child;
use tokio::{net::UnixStream, time::timeout};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    Worker,
    Journal,
}

impl Service {
    fn accepts(self, phase: Phase, uid: u32) -> bool {
        match self {
            Self::Worker => uid == WORKER_UID && phase != Phase::Confirm,
            Self::Journal => !matches!(uid, 0 | u32::MAX | WORKER_UID) && phase != Phase::Gap,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    request: Request,
    service: Service,
    recipient: i32,
    actor_pid: i32,
    actor_uid: u32,
}

impl Authorized<'_> {
    /// Called by the launcher for each of the children it will hand off.
    /// No claim about the actor identity comes from the child.
    pub async fn admit(
        &mut self,
        mut socket: UnixStream,
        service: Service,
        child: &mut Child,
    ) -> Result<(), Closed> {
        if !self.usable {
            return Err(Closed::Session);
        }
        self.usable = false;
        let actor = self.control.peer_cred().map_err(|_| Closed::Session)?;
        let peer = socket.peer_cred().map_err(|_| Closed::Session)?;
        let actor_pid = child_pid(self.actor)?;
        let recipient = child_pid(child)?;
        let (slot, uid) = match service {
            Service::Worker => (&mut self.worker, WORKER_UID),
            Service::Journal => (&mut self.journal, self.journal_uid),
        };
        if slot.is_some()
            || peer.uid() != uid
            || peer.pid() != Some(recipient)
            || !service.accepts(self.request.phase, peer.uid())
            || actor.uid() == peer.uid()
            || actor.pid() != Some(actor_pid)
        {
            return Err(Closed::Session);
        }
        let ticket = Ticket {
            request: Request::new(&self.request.binding, self.request.phase)?,
            service,
            recipient,
            actor_pid,
            actor_uid: actor.uid(),
        };
        timeout(HANDSHAKE, send(&mut socket, &ticket))
            .await
            .map_err(|_| Closed::Session)??;
        *slot = Some(recipient);
        self.usable = true;
        Ok(())
    }
}

/// A single connected producer endpoint, constructed only after both pins.
/// Consumption transfers the socket exactly once to the selected service.
pub struct Channel {
    socket: UnixStream,
    ticket: Ticket,
}

impl std::fmt::Debug for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Channel").finish_non_exhaustive()
    }
}

impl Channel {
    /// An executable selected for one job cannot consume a different
    /// ticket, even if the same database role serves both jobs.
    pub fn check_program(&self, program: super::Program) -> Result<(), Closed> {
        if self.ticket.service != program.service() || self.ticket.request.phase != program.phase()
        {
            return Err(Closed::Session);
        }
        Ok(())
    }

    pub async fn receive(mut control: UnixStream, socket: UnixStream) -> Result<Self, Closed> {
        let supervisor = parent(&control)?;
        let ticket: Ticket = timeout(HANDSHAKE, single(&mut control))
            .await
            .map_err(|_| Closed::Session)??;
        let peer = socket.peer_cred().map_err(|_| Closed::Session)?;
        let uid = rustix::process::geteuid().as_raw();
        if ticket.recipient != pid()
            || !ticket.service.accepts(ticket.request.phase, uid)
            || ticket.actor_pid <= 0
            || ticket.actor_pid == supervisor
            || ticket.actor_pid == pid()
            || matches!(ticket.actor_uid, 0 | u32::MAX | WORKER_UID)
            || ticket.actor_uid == uid
            || peer.pid() != Some(ticket.actor_pid)
            || peer.uid() != ticket.actor_uid
        {
            return Err(Closed::Session);
        }
        Request::new(&ticket.request.binding, ticket.request.phase)?;
        Ok(Self { socket, ticket })
    }

    pub fn into_parts(self, service: Service) -> Result<(Binding, Phase, UnixStream), Closed> {
        if self.ticket.service != service {
            return Err(Closed::Session);
        }
        Ok((
            self.ticket.request.binding,
            self.ticket.request.phase,
            self.socket,
        ))
    }
}
