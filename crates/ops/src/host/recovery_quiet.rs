//! An unchanged journal has no fenced node. Both hosts must answer
//! for this pause. These observations are not a durable writer fence.
use super::{Closed, Endpoint, Node, RecoveryHold, Registration, Slot, session, wire};
use crate::fencing::node_step::NodeStep;
use crate::host::{Services, writer_sessions};
use crate::restore::{core::cut_file::Header, journal::coverage::Identity};
use crate::restore::{
    core::host_record::{HostRecord, State, parse_lsn},
    journal::live::Witness,
};
use metrilark_ingestion::budget_sampler::seed::Cursor;
use metrilark_ingestion::journal_guard::RecoveryObservation;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    environment: String,
    operation: Uuid,
    pause: Uuid,
    nonce: Uuid,
    slot: String,
    cursor: Cursor,
    volume: Uuid,
    candidate: Option<(Uuid, Uuid)>,
    primary: Identity,
    boundary: Option<(u64, [u8; 32])>,
}

impl Request {
    fn check(&self, slot: Slot, operation: Uuid) -> Result<(), Closed> {
        self.cursor.validate()?;
        if self.version != 4
            || self.primary.system == 0
            || self.primary.timeline == 0
            || self.primary.database <= 0
            || self
                .boundary
                .is_some_and(|(flush, bootstrap)| flush == 0 || bootstrap == [0; 32])
            || self.environment != "test"
            || operation.is_nil()
            || self.operation != operation
            || self.slot != slot.as_str()
            || self.nonce.is_nil()
            || self.pause.is_nil()
            || self.volume.is_nil()
            || self.cursor.position.is_none()
            || self.cursor.origin.epoch != 1
            || self.candidate.is_some_and(|(volume, assignment)| {
                volume.is_nil() || volume == self.volume || assignment.is_nil()
            })
        {
            return Err(Closed::Provenance);
        }
        Ok(())
    }

    fn accepts(&self, slot: Slot, record: Option<&HostRecord>) -> bool {
        let Some(r) = record else {
            // An unassigned standby has no claim on the parent.
            return slot == Slot::B && self.candidate.is_none();
        };
        let origin = self.cursor.origin;
        if r.slot != slot
            || r.dataset != origin.dataset_id
            || r.activation != origin.activation_id
            || self.boundary.is_some_and(|(_, bootstrap)| {
                r.receipt_sha256 != metrilark_ingestion::journal_readback::hex(&bootstrap)
            })
        {
            return false;
        }
        match slot {
            Slot::A => session::bootstrap_record(r, self.volume),
            Slot::B => self.candidate.is_some_and(|(volume, assignment)| {
                r.state == State::Eligible
                    && r.generation == 1
                    && r.volume_incarnation == volume
                    && r.assignment == Some(assignment)
                    && r.registered_lsn
                        .as_deref()
                        .and_then(parse_lsn)
                        .is_some_and(|lsn| {
                            lsn > 0 && self.boundary.is_none_or(|(flush, _)| lsn <= flush)
                        })
                    && r.operation.is_none()
                    && r.child_generation.is_none()
            }),
        }
    }
    fn observed(&self, slot: Slot, actual: &RecoveryObservation) -> bool {
        actual.system == self.primary.system
            && actual.timeline == self.primary.timeline
            && actual.database == self.primary.database
            && actual.standby == (slot == Slot::B)
            && (actual.standby || actual.started == self.primary.started)
            && actual.durable > 0
            && self
                .boundary
                .is_none_or(|(flush, _)| actual.durable >= flush)
            && actual.writers == 0
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    request: Request,
    actual: RecoveryObservation,
    registration: [u8; 32],
}

impl Answer {
    fn verify(&self, slot: Slot, request: &Request) -> Result<(), Closed> {
        if self.request != *request
            || !request.observed(slot, &self.actual)
            || self.registration == [0; 32]
        {
            return Err(Closed::Conflict);
        }
        Ok(())
    }
}

// Keep paths and account details local. A recovered operation must use
// the same non-secret service registration, slot owner and volume record.
fn registration(
    config: &Registration,
    owner: u32,
    record: Option<&HostRecord>,
) -> Result<[u8; 32], Closed> {
    let mut hash = Sha256::new().chain_update(b"metrilark-recovery-registration-v1\0");
    serde_json::to_writer(&mut hash, &(config, owner, record.map(HostRecord::encode)))
        .map_err(|_| Closed::Session)?;
    Ok(hash.finalize().into())
}

pub(in crate::host) async fn quiet_node(
    node: &Node,
    hold: &RecoveryHold,
    operation: Uuid,
    services: &mut impl Services,
) -> Result<(), Closed> {
    // Bounded on its own like the probe's request (item 4): an idle peer
    // ends here, not at the step's whole deadline.
    let request: Request = tokio::time::timeout(super::REQUEST_LIMIT, async {
        let mut input = tokio::io::stdin();
        let request = wire::read(&mut input).await?;
        wire::end(&mut input).await?;
        Ok::<Request, Closed>(request)
    })
    .await
    .map_err(|_| Closed::Session)??;
    let slot = node.slot;
    request.check(slot, operation)?;
    let (config, owner) = Registration::load(slot)?;
    if config.environment != "test" {
        return Err(Closed::Session);
    }
    let lock = hold.record();
    let record = lock.read().map_err(|_| Closed::Session)?;
    if !request.accepts(slot, record.as_ref()) {
        return Err(Closed::Provenance);
    }
    let mut observe = || {
        services
            .recovery_instances(slot)
            .map_err(|_| Closed::Session)
    };
    let before = observe()?;
    let actual = writer_sessions::observe_locked(node)
        .await
        .map_err(|_| Closed::Session)?;
    if !request.observed(slot, &actual) {
        return Err(Closed::Conflict);
    }
    if before != observe()? || record != lock.read().map_err(|_| Closed::Session)? {
        return Err(Closed::Conflict);
    }
    let pin = registration(&config, owner, record.as_ref())?;
    let (current, uid) = Registration::load(slot)?;
    if registration(&current, uid, record.as_ref())? != pin {
        return Err(Closed::Conflict);
    }
    let reply = Answer {
        request,
        actual,
        registration: Sha256::new()
            .chain_update(b"metrilark-recovery-host-v1\0")
            .chain_update(pin)
            .chain_update(before)
            .finalize()
            .into(),
    };
    reply.verify(slot, &reply.request)?;
    let mut out = tokio::io::stdout();
    wire::write(&mut out, &reply).await?;
    out.flush().await.map_err(|_| Closed::Session)
}

/// The primary start time is bound by the journal witness. The standby
/// has its own postmaster and may have started at a different instant.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct QuietPair {
    pub(crate) registrations: [u8; 32],
    standby_started: chrono::DateTime<chrono::Utc>,
}

/// Only a successful comparison with the original header can supply the
/// boundary for a later probe. It does not replace checking the cut files.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct QuietPin {
    pair: QuietPair,
    flush: u64,
    bootstrap: [u8; 32],
}

impl QuietPin {
    pub(crate) fn from_cut(header: &Header, pair: QuietPair) -> Result<Self, Closed> {
        if header.registrations_sha256 != pair.registrations
            || pair.registrations == [0; 32]
            || header.bootstrap_sha256 == [0; 32]
            || header.flush_lsn == 0
        {
            return Err(Closed::Conflict);
        }
        Ok(Self {
            pair,
            flush: header.flush_lsn,
            bootstrap: header.bootstrap_sha256,
        })
    }

    pub(crate) async fn recheck(
        &self,
        endpoint: Endpoint<'_>,
        operation: Uuid,
        pause: Uuid,
        cursor: Cursor,
        witness: &Witness,
        flush: u64,
    ) -> Result<(), Closed> {
        if flush < self.flush || self.pair.registrations == [0; 32] {
            return Err(Closed::Conflict);
        }
        let current = observe_pair(
            endpoint,
            operation,
            pause,
            cursor,
            witness,
            Some((self.flush, self.bootstrap)),
        )
        .await?;
        if current != self.pair {
            return Err(Closed::Conflict);
        }
        Ok(())
    }
}

pub(crate) async fn check_cut(
    endpoint: Endpoint<'_>,
    operation: Uuid,
    pause: Uuid,
    cursor: Cursor,
    witness: &Witness,
    header: Option<&Header>,
) -> Result<QuietPair, Closed> {
    if let Some(h) = header
        && (h.operation != operation
            || h.pause != pause
            || h.volume != witness.volume
            || h.dataset != cursor.origin.dataset_id
            || h.activation != cursor.origin.activation_id
            || h.timeline != witness.identity.timeline
            || h.system_identifier != witness.identity.system)
    {
        return Err(Closed::Conflict);
    }
    let boundary = header.map(|h| (h.flush_lsn, h.bootstrap_sha256));
    let pair = observe_pair(endpoint, operation, pause, cursor, witness, boundary).await?;
    if header.is_some_and(|h| h.registrations_sha256 != pair.registrations) {
        return Err(Closed::Conflict);
    }
    Ok(pair)
}

async fn observe_pair(
    endpoint: Endpoint<'_>,
    operation: Uuid,
    pause: Uuid,
    cursor: Cursor,
    witness: &Witness,
    boundary: Option<(u64, [u8; 32])>,
) -> Result<QuietPair, Closed> {
    let Endpoint::Remote(nodes, Slot::A) = endpoint else {
        return Err(Closed::Session);
    };
    if nodes.environment() != "test" || nodes.installation(Slot::A) == nodes.installation(Slot::B) {
        return Err(Closed::Session);
    }
    let mut standby_started = None;
    let mut pair = Sha256::new().chain_update(b"metrilark-recovery-pair-v1\0");
    for slot in [Slot::B, Slot::A] {
        let installation = nodes.installation(slot);
        if installation.is_nil() {
            return Err(Closed::Session);
        }
        let step = NodeStep::RecoveryQuiet(slot);
        let request = Request {
            version: 4,
            primary: witness.identity.clone(),
            boundary,
            environment: "test".into(),
            operation,
            pause,
            cursor,
            nonce: Uuid::new_v4(),
            slot: slot.as_str().into(),
            volume: witness.volume,
            candidate: witness.candidate,
        };
        request.check(slot, operation)?;
        let (registration, started) = session::exchange(
            nodes,
            slot,
            step,
            operation,
            request,
            async |reader, request| {
                let answer: Answer = wire::read(reader).await?;
                session::finish(reader, slot, step, operation).await?;
                answer.verify(slot, &request)?;
                Ok((answer.registration, answer.actual.started))
            },
        )
        .await?;
        if slot == Slot::B {
            standby_started = Some(started);
        }
        pair.update(slot.as_str().as_bytes());
        pair.update(installation.as_bytes());
        pair.update(registration);
    }
    Ok(QuietPair {
        registrations: pair.finalize().into(),
        standby_started: standby_started.ok_or(Closed::Session)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fencing::fake::{candidate, id, writer};

    fn request() -> Request {
        let op = super::super::tests::job().op;
        Request {
            version: 4,
            primary: Identity {
                system: 99,
                timeline: 1,
                database: 42,
                started: chrono::DateTime::UNIX_EPOCH,
            },
            boundary: None,
            environment: "test".into(),
            operation: op.operation_id,
            nonce: id(8),
            pause: id(9),
            slot: "slot_a".into(),
            cursor: op.source.cp_cursor,
            volume: id(20),
            candidate: Some((id(21), id(40))),
        }
    }

    #[test]
    fn only_a_matching_test_pause_on_the_correct_slot_is_observed() {
        let r = request();
        let op = r.operation;
        assert!(r.check(Slot::A, op).is_ok());
        assert!(r.check(Slot::B, op).is_err());
        assert!(r.check(Slot::A, id(10)).is_err());
        for i in 0..9 {
            let mut other = r.clone();
            match i {
                0 => other.version = 3,
                1 => other.environment = "production".into(),
                2 => other.pause = Uuid::nil(),
                3 => other.nonce = Uuid::nil(),
                4 => other.volume = Uuid::nil(),
                5 => other.cursor.position = None,
                6 => other.cursor.origin.epoch = 2,
                7 => other.candidate = Some((id(20), id(40))),
                _ => other.candidate = Some((id(21), Uuid::nil())),
            }
            assert!(other.check(Slot::A, op).is_err());
        }
    }
    #[test]
    fn the_volume_and_optional_assignment_must_match_local_records() {
        let mut r = request();
        let a = HostRecord {
            activation: id(2),
            generation: 1,
            operation: None,
            assignment: None,
            ..writer(Slot::A, 20)
        };
        let b = HostRecord {
            activation: id(2),
            generation: 1,
            ..candidate()
        };
        assert!(r.accepts(Slot::A, Some(&a)));
        assert!(!r.accepts(Slot::A, None));
        assert!(!r.accepts(Slot::A, Some(&b)));
        assert!(!r.accepts(Slot::B, None));
        assert!(r.accepts(Slot::B, Some(&b)));
        let mut bound = r.clone();
        bound.boundary = Some((0x3000060, [0xab; 32]));
        assert!(bound.accepts(Slot::A, Some(&a)));
        assert!(bound.accepts(Slot::B, Some(&b)));
        let mut changed = b.clone();
        changed.receipt_sha256 = "ac".repeat(32);
        assert!(!bound.accepts(Slot::B, Some(&changed)));
        bound.boundary = Some((0x300005f, [0xab; 32]));
        assert!(!bound.accepts(Slot::B, Some(&b)));
        for i in 0..9 {
            let mut bad = b.clone();
            match i {
                0 => bad.generation = 2,
                1 => bad.operation = Some(id(9)),
                2 => bad.assignment = Some(id(8)),
                3 => bad.state = State::Active,
                4 => bad.registered_lsn = Some("0/0".into()),
                5 => bad.volume_incarnation = id(20),
                6 => bad.child_generation = Some(2),
                7 => bad.activation = id(11),
                _ => bad.dataset = id(31),
            }
            assert!(!r.accepts(Slot::B, Some(&bad)));
        }
        r.candidate = None;
        assert!(!r.accepts(Slot::B, Some(&b)));
        assert!(r.accepts(Slot::B, None));
    }
    #[test]
    fn a_cut_pins_both_service_accounts_the_owner_and_volume_record() {
        use super::super::Database;
        let db = || Database {
            host: "control-pg".into(),
            port: 5432,
            database: "metrilark".into(),
        };
        let config = || Registration {
            version: 2,
            slot: "slot_a".into(),
            environment: "test".into(),
            sampler_uid: 22002,
            sampler_gid: 22002,
            ledger: db(),
            sampler: db(),
        };
        let r = writer(Slot::A, 20);
        let expected = registration(&config(), 2101, Some(&r)).unwrap();
        assert_ne!(expected, registration(&config(), 2102, Some(&r)).unwrap());
        assert_ne!(expected, registration(&config(), 2101, None).unwrap());
        for i in 0..6 {
            let mut cfg = config();
            let mut host = r.clone();
            match i {
                0 => cfg.ledger.host = "other-db".into(),
                1 => cfg.sampler.port += 1,
                2 => cfg.sampler_uid += 1,
                3 => host.volume_incarnation = id(90),
                4 => host.activation = id(91),
                _ => host.receipt_sha256 = "45".repeat(32),
            }
            assert_ne!(expected, registration(&cfg, 2101, Some(&host)).unwrap());
        }
    }

    #[test]
    fn standby_must_replay_the_pinned_cut_on_the_same_system() {
        let mut r = request();
        r.boundary = Some((12, [1; 32]));
        let mut obs = RecoveryObservation {
            system: 99,
            timeline: 1,
            database: 42,
            started: chrono::DateTime::UNIX_EPOCH,
            standby: false,
            durable: 12,
            writers: 0,
        };
        assert!(r.observed(Slot::A, &obs));
        obs.started += chrono::Duration::seconds(1);
        assert!(!r.observed(Slot::A, &obs));
        obs.standby = true;
        assert!(r.observed(Slot::B, &obs));
        obs.durable = 11;
        assert!(!r.observed(Slot::B, &obs));
        obs.durable = 20;
        obs.timeline = 2;
        assert!(!r.observed(Slot::B, &obs));
        obs.timeline = 1;
        obs.system = 77;
        assert!(!r.observed(Slot::B, &obs));
    }
}
