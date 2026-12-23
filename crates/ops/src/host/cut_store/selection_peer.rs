//! Two independently registered state roots. Always lock A before B.
//! The survivor can show the selection but cannot authorize a recovery.
use super::{
    CLOSED, Deserialize, Directory, File, Hash, HostError, HostRecord, LedgerPin, Node,
    PlannedLedger, Record, RecordLock, SESSION, Serialize, Slot, Utc, Uuid, access,
    bootstrap_record, installation, io, publish_checked, read, refused,
};
use crate::{
    host::node::SlotChange,
    restore::{
        core::{
            cut_file::Header,
            host_record::{State, parse_lsn},
        },
        journal::{cursors, live, rollback::CursorLead},
    },
};
use metrilark_ingestion::budget_sampler::seed::{Cursor, Origin, Position};
use sqlx::PgPool;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Replica {
    volume: Uuid,
    assignment: Uuid,
    registered_lsn: u64,
    source: Hash,
}

impl Replica {
    pub(super) fn matches_header(&self, header: &Header) -> bool {
        self.source == header.source_sha256 && self.registered_lsn <= header.flush_lsn
    }
    fn matches(&self, host: &HostRecord) -> bool {
        host.slot == Slot::B
            && host.state == State::Eligible
            && host.generation == 1
            && host.volume_incarnation == self.volume
            && host.assignment == Some(self.assignment)
            && host.registered_lsn.as_deref().and_then(parse_lsn) == Some(self.registered_lsn)
            && host.operation.is_none()
            && host.child_generation.is_none()
    }
}

impl Record {
    pub(super) fn matches(&self, host: &HostRecord, id: Uuid) -> bool {
        if id.is_nil()
            || self.operation != id
            || self.dataset != host.dataset
            || self.activation != host.activation
            || self.bootstrap != host.receipt_sha256
            || self.volume.is_nil()
        {
            return false;
        }
        match (self.version, self.installations) {
            (1 | 2, None) => {}
            (3, Some([a, b])) if !a.is_nil() && !b.is_nil() && a != b => {}
            _ => return false,
        }
        match (self.version, &self.replica) {
            (1, None) => bootstrap_record(host, self.volume),
            (2 | 3, Some(b)) => {
                !b.volume.is_nil()
                    && b.volume != self.volume
                    && !b.assignment.is_nil()
                    && b.source != [0; 32]
                    && b.registered_lsn > 0
                    && match host.slot {
                        Slot::A => bootstrap_record(host, self.volume),
                        Slot::B => b.matches(host),
                    }
            }
            _ => false,
        }
    }
}

pub(in crate::host::cut_store) struct StandbyLock {
    change: SlotChange,
    owner: u32,
    lock: RecordLock,
}

impl StandbyLock {
    pub(in crate::host::cut_store) fn take(node: &Node) -> Result<Self, HostError> {
        node.own(Slot::B)?;
        let change = node.changing_slot()?;
        if node.marker(SESSION)?.is_some() {
            return Err(CLOSED);
        }
        Ok(Self {
            change,
            owner: node.state_owner(),
            lock: node.store().lock().map_err(|_| CLOSED)?,
        })
    }

    fn host(&self) -> io::Result<HostRecord> {
        let r = self
            .lock
            .read()
            .map_err(|_| refused())?
            .ok_or_else(refused)?;
        if r.slot != Slot::B {
            return Err(refused());
        }
        Ok(r)
    }
    fn read(&self, id: Uuid) -> io::Result<Option<Record>> {
        read(self.change.directory(), self.owner, &self.host()?, id)
    }
    pub(in crate::host::cut_store) fn check(
        &self,
        id: Uuid,
        expected: Hash,
    ) -> Result<(), HostError> {
        let record = self.read(id).map_err(|_| CLOSED)?.ok_or(CLOSED)?;
        if record.digest().map_err(|_| CLOSED)? != expected
            || record.ledger.point.expires_at <= Utc::now()
        {
            return Err(CLOSED);
        }
        Ok(())
    }
}

/// Read-only incident evidence. No constructor for Retained or a cut.
pub fn standby_pin(node: &Node, id: Uuid) -> Result<LedgerPin, HostError> {
    let b = StandbyLock::take(node)?;
    let record = b.read(id).map_err(|_| CLOSED)?.ok_or(CLOSED)?;
    b.check(id, record.digest().map_err(|_| CLOSED)?)?;
    Ok(record.ledger)
}

pub(super) fn original(a: &Node, b: Option<&Node>, id: Uuid) -> Result<Record, HostError> {
    access(a, id, |state, uid, host| {
        let original = read(state, uid, host, id)?.ok_or_else(refused)?;
        match (&original.replica, b) {
            (None, None) => {}
            (Some(_), Some(b)) => {
                let lock = StandbyLock::take(b).map_err(|_| refused())?;
                if lock.read(id)?.as_ref() != Some(&original) {
                    return Err(refused());
                }
            }
            _ => return Err(refused()),
        }
        if original.ledger.point.expires_at <= Utc::now() {
            return Err(refused());
        }
        Ok(original)
    })
}

// Derived only from the paused journal. A caller cannot supply a volume,
// assignment, WAL boundary or digest to the public entry point.
pub(super) struct Registration {
    pub(super) origin: Origin,
    pub(super) primary: Uuid,
    pub(super) candidate: (Uuid, Uuid),
    pub(super) source: Hash,
    pub(super) flush: u64,
}

impl Registration {
    pub(super) fn build(
        &self,
        host: &HostRecord,
        replica: &HostRecord,
        id: Uuid,
        pin: LedgerPin,
    ) -> io::Result<Record> {
        if host.slot != Slot::A || replica.slot != Slot::B {
            return Err(refused());
        }
        if host.volume_incarnation != self.primary
            || host.dataset != self.origin.dataset_id
            || host.activation != self.origin.activation_id
            || self.origin.epoch != 1
            || pin.point.expires_at <= Utc::now()
        {
            return Err(refused());
        }
        let registered_lsn = replica
            .registered_lsn
            .as_deref()
            .and_then(parse_lsn)
            .ok_or_else(refused)?;
        let value = Record {
            version: 2,
            replica: Some(Replica {
                volume: self.candidate.0,
                assignment: self.candidate.1,
                registered_lsn,
                source: self.source,
            }),
            ..Record::new(host, id, pin)
        };
        if registered_lsn > self.flush || !value.matches(host, id) || !value.matches(replica, id) {
            return Err(refused());
        }
        Ok(value)
    }

    pub(super) fn save(
        &self,
        a: &Node,
        b: &Node,
        id: Uuid,
        pin: LedgerPin,
        mut confirm: impl FnMut() -> io::Result<()>,
    ) -> Result<(), HostError> {
        access(a, id, |dir, owner, host| {
            let peer = StandbyLock::take(b).map_err(|_| refused())?;
            let replica = peer.host()?;
            let mut value = self.build(host, &replica, id, pin)?;
            match (
                installation(dir, owner)?,
                installation(peer.change.directory(), peer.owner)?,
            ) {
                (None, None) => {}
                (Some(a), Some(b)) if a != b => {
                    value.version = 3;
                    value.installations = Some([a, b]);
                }
                _ => return Err(refused()),
            }
            let other = peer.change.directory();
            let name = id.to_string();
            match (read(dir, owner, host, id)?, peer.read(id)?) {
                (Some(left), Some(right)) if left == value && right == value => {}
                (None, None)
                    if !Directory::claimed(dir, owner, &name)?
                        && !Directory::claimed(other, peer.owner, &name)? =>
                {
                    // Interruption leaves an unconfirmed claim. Never fill
                    // in the missing side on a later attempt.
                    let saved = publish_checked(dir, owner, host, value, &mut confirm)?;
                    publish_checked(other, peer.owner, &replica, saved, &mut confirm)?;
                    return read_pair(dir, owner, host, &peer, id);
                }
                _ => return Err(refused()),
            }
            Ok(value)
        })
        .map(drop)
    }
}

fn read_pair(
    dir: &File,
    owner: u32,
    host: &HostRecord,
    b: &StandbyLock,
    id: Uuid,
) -> io::Result<Record> {
    let left = read(dir, owner, host, id)?.ok_or_else(refused)?;
    if b.read(id)?.as_ref() != Some(&left) {
        return Err(refused());
    }
    Ok(left)
}

/// Collect the original assignment under the processing leader key and
/// a shared journal lock. The storage calls here involve no bucket I/O.
pub async fn retain_pair(
    a: &Node,
    b: &Node,
    id: Uuid,
    chosen: &PlannedLedger,
    journal: &PgPool,
) -> Result<(), HostError> {
    let (a, b) = (a.clone(), b.clone());
    with_registration(
        id,
        chosen,
        journal,
        async move |registration, pin, check| {
            // A dropped JoinHandle does not stop filesystem work. Require
            // the live monitor before each of the four durable creates.
            let check = tokio::task::spawn_blocking(move || {
                registration.save(&a, &b, id, pin, || {
                    check.blocking_confirm().map_err(|_| refused())
                })?;
                Ok::<_, HostError>(check)
            })
            .await
            .map_err(|_| CLOSED)??;
            Ok(check)
        },
    )
    .await
}

pub(super) async fn with_registration(
    id: Uuid,
    chosen: &PlannedLedger,
    journal: &PgPool,
    action: impl AsyncFnOnce(Registration, LedgerPin, live::Recheck) -> Result<live::Recheck, HostError>,
) -> Result<(), HostError> {
    let ledger = cursors::snapshot(journal)
        .await
        .map_err(|_| CLOSED)?
        .ledger_position
        .ok_or(CLOSED)?;
    let origin = Origin {
        dataset_id: ledger.dataset_id,
        activation_id: ledger.activation_id,
        epoch: ledger.epoch,
    };
    if id.is_nil()
        || !chosen
            .copy()
            .matches_origin(origin.dataset_id, origin.activation_id, 1)
    {
        return Err(CLOSED);
    }
    let cursor = Cursor {
        origin,
        position: ledger.position.map(|p| Position {
            txid: p.txid,
            seq: p.seq,
        }),
    };
    let mut leader = CursorLead::take(journal).await.map_err(|_| CLOSED)?;
    let mut guard = live::hold(journal, cursor).await.map_err(|_| CLOSED)?;
    let flush = guard.flush_lsn;
    let pin = chosen.copy().pin().clone();
    let saved = guard
        .monitor(&mut leader, async move |witness, _, check| {
            let registration = Registration {
                origin,
                primary: witness.volume,
                candidate: witness.candidate.ok_or(CLOSED)?,
                source: witness.source_digest().map_err(|_| CLOSED)?,
                flush,
            };
            check.confirm().await.map_err(|_| CLOSED)?;
            let check = action(registration, pin, check).await?;
            check.confirm().await.map_err(|_| CLOSED)
        })
        .await
        .map_err(|_| CLOSED)?;
    guard.release().await.map_err(|_| CLOSED)?;
    leader.release().await;
    saved
}
