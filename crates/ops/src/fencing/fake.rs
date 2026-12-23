//! The fake adapters of the operator tests (owned local fixture until
//! O-1/O-9): an in-memory journal with the SQL helpers' CAS rules, the
//! local actor, the seed producer, the provider, the applications and the
//! rebuild of a slot. Every call lands in one shared log, in order.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{TimeZone as _, Utc};
use metrilark_ingestion::budget_sampler::seed::{
    ArtifactKind, Closed, Cursor, Envelope, FinalLedgerReceipt, HeldSource, Marker, Operation,
    OrganizationScope, Origin, Outcome, Receipt, Scope, SourceContext, StagedInput,
};
use serde_json::Value;
use uuid::Uuid;

use super::drain::{Writers, WritersError};
use super::evidence::{Certificate, CertificateKind};
use super::operator::{AfterPublish, PromotionProof, SeedSession};
use super::provider::{Fact, FenceTags, NodeFence, ProviderError, ProviderFence, RebuildPeer};
use super::rejoin::SlotRebuild;
use super::{Deadlines, Stopped};
use crate::restore::core::allocator::{
    AllocatorError, ControlPlaneReadback, JournalPrimary, JournalTarget, Meta, Phase, Reserved,
};
use crate::restore::core::host_record::{HostRecord, RecordStore, Slot, State};
use crate::restore::core::promote_actor::{
    ClusterStatus, LocalActor, Pgdata, PromoteError, PromotionReceipt,
};
use crate::restore::core::rejoin::RebuiltVolume;
use crate::restore::core::seed::{SeedSteps, WindowPins, seed_operation};
use metrilark_ingestion::journal_init::host_record::RECORD_NAME;

pub fn id(value: u128) -> Uuid {
    Uuid::from_u128(value)
}

pub const OPERATION: u128 = 50;
pub const SYSTEM_IDENTIFIER: u64 = 7_300_000_000_000_000_001;

/// Calls in the order they happened, shared by every fake of one test.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<&'static str>>>);

impl Log {
    pub fn push(&self, call: &'static str) {
        self.0.lock().expect("log").push(call);
    }
    pub fn calls(&self) -> Vec<&'static str> {
        self.0.lock().expect("log").clone()
    }
    pub fn has(&self, call: &str) -> bool {
        self.calls().contains(&call)
    }
    /// Position of the first `call`; panics if it never happened.
    pub fn at(&self, call: &str) -> usize {
        let calls = self.calls();
        calls
            .iter()
            .position(|seen| *seen == call)
            .unwrap_or_else(|| panic!("{call} never called: {calls:?}"))
    }
}

/// A scratch directory per test, removed on drop.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("mlk-fencing-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch");
        Self(path)
    }
    pub fn store(&self, name: &str) -> RecordStore {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).expect("record dir");
        RecordStore::new(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("fencing scratch cleanup failed: {error:?}");
        }
    }
}

/// e3 active on slot a with slot b (incarnation 21) registered under assignment 40.
pub fn meta() -> Meta {
    Meta {
        dataset: id(1),
        generation: 3,
        activation: id(30),
        phase: Phase::Active,
        active_slot: Slot::A,
        incarnation: id(10),
        designated_target: Some(Slot::B),
        target_incarnation: Some(id(21)),
        assignment: Some(id(40)),
        operation: Some(id(29)),
    }
}

pub fn writer(slot: Slot, incarnation: u128) -> HostRecord {
    HostRecord {
        slot,
        dataset: id(1),
        volume_incarnation: id(incarnation),
        state: State::Active,
        generation: 3,
        activation: id(30),
        child_generation: None,
        assignment: Some(id(31)),
        operation: Some(id(29)),
        receipt_sha256: "ab".repeat(32),
        registered_lsn: None,
    }
}

pub fn candidate() -> HostRecord {
    HostRecord {
        slot: Slot::B,
        volume_incarnation: id(21),
        state: State::Eligible,
        assignment: Some(id(40)),
        operation: None,
        registered_lsn: Some("0/3000060".into()),
        ..writer(Slot::B, 21)
    }
}

/// The journal primary, with its replica for `JournalTarget`.
pub struct Journal {
    pub log: Log,
    pub meta: Arc<Mutex<Meta>>,
    /// A `budget_sampler` session is connected (`reserve_generation` refuses).
    pub sampler: Arc<Mutex<bool>>,
    /// The reserve's SQL answer, if it refuses (`AllocatorError::Journal`).
    pub reserve_refusal: Option<&'static str>,
}

impl Journal {
    fn now(&self) -> Meta {
        self.meta.lock().expect("meta").clone()
    }
    fn set(&self, meta: Meta) {
        *self.meta.lock().expect("meta") = meta;
    }
}

impl JournalPrimary for Journal {
    async fn meta(&mut self) -> Result<Meta, AllocatorError> {
        Ok(self.now())
    }
    async fn register_candidate(
        &mut self,
        parent: &Meta,
        expected: Option<Uuid>,
        target: Slot,
        incarnation: Uuid,
        assignment: Uuid,
    ) -> Result<(), AllocatorError> {
        self.log.push("register");
        let meta = self.now();
        // As the SQL helper: an exact retry returns without a write.
        let exact = (
            meta.designated_target,
            meta.target_incarnation,
            meta.assignment,
        ) == (Some(target), Some(incarnation), Some(assignment));
        if exact {
            return Ok(());
        }
        if parent.generation != meta.generation || expected != meta.assignment {
            return Err(AllocatorError::Journal("cas_refused"));
        }
        self.set(Meta {
            designated_target: Some(target),
            target_incarnation: Some(incarnation),
            assignment: Some(assignment),
            ..meta
        });
        Ok(())
    }
    async fn flush_lsn(&mut self) -> Result<String, AllocatorError> {
        Ok("0/5000060".into())
    }
    async fn reserve(
        &mut self,
        parent: i32,
        activation: Uuid,
        assignment: Uuid,
        operation: Uuid,
        evidence: &Value,
    ) -> Result<i32, AllocatorError> {
        self.log.push("reserve");
        if let Some(code) = self.reserve_refusal {
            return Err(AllocatorError::Journal(code));
        }
        if *self.sampler.lock().expect("sampler") {
            return Err(AllocatorError::Journal("budget_sampler_connected"));
        }
        let meta = self.now();
        let evidence_ok = evidence["operation_id"] == operation.to_string()
            && evidence["coverage_bytes"].as_u64().is_some();
        if !evidence_ok
            || meta.generation != parent
            || meta.activation != activation
            || meta.assignment != Some(assignment)
        {
            return Err(AllocatorError::Journal("cas_refused"));
        }
        let (Some(slot), Some(incarnation)) = (meta.designated_target, meta.target_incarnation)
        else {
            return Err(AllocatorError::Journal("cas_refused"));
        };
        self.set(Meta {
            generation: parent + 1,
            activation: id(90),
            phase: Phase::Pending,
            active_slot: slot,
            incarnation,
            designated_target: None,
            target_incarnation: None,
            assignment: None,
            operation: Some(operation),
            ..meta
        });
        Ok(parent + 1)
    }
    async fn publish(&mut self, child: i32, operation: Uuid) -> Result<(), AllocatorError> {
        self.log.push("publish");
        let meta = self.now();
        if meta.generation != child || meta.operation != Some(operation) {
            return Err(AllocatorError::Journal("cas_refused"));
        }
        self.set(Meta {
            phase: Phase::Active,
            ..meta
        });
        Ok(())
    }
}

/// The candidate standby: it replayed everything and shows the primary's meta.
pub struct Replica {
    pub meta: Arc<Mutex<Meta>>,
}

impl JournalTarget for Replica {
    async fn await_replay(&mut self, _lsn: u64) -> Result<bool, AllocatorError> {
        Ok(true)
    }
    async fn meta(&mut self) -> Result<Meta, AllocatorError> {
        Ok(self.meta.lock().expect("meta").clone())
    }
}

/// The local actor of slot b's PGDATA.
pub struct Actor {
    pub log: Log,
    pub promoted: bool,
    pub receipt: Option<PromotionReceipt>,
}

impl LocalActor for Actor {
    async fn status(&mut self, pgdata: Pgdata) -> Result<ClusterStatus, PromoteError> {
        Ok(ClusterStatus {
            peer_service: pgdata.service().into(),
            system_identifier: SYSTEM_IDENTIFIER,
            in_recovery: !self.promoted,
            timeline: if self.promoted { 2 } else { 1 },
            fork_lsn: self.promoted.then(|| "0/3000060".into()),
        })
    }
    async fn promote(&mut self, _pgdata: Pgdata) -> Result<(), PromoteError> {
        // A promoted cluster cannot be promoted again: a resume must not try.
        if self.promoted {
            return Err(PromoteError::Refused("promoted_twice"));
        }
        self.log.push("promote");
        self.promoted = true;
        Ok(())
    }
    async fn receipt(
        &mut self,
        _operation: Uuid,
    ) -> Result<Option<PromotionReceipt>, PromoteError> {
        Ok(self.receipt.clone())
    }
    async fn write_receipt(&mut self, receipt: &PromotionReceipt) -> Result<(), PromoteError> {
        self.receipt = Some(receipt.clone());
        Ok(())
    }
}

/// The seed operation of the failover: its id is the journal operation.
pub fn seed_plan() -> Operation {
    let origin = |epoch: i32, activation: u128| Origin {
        dataset_id: id(1),
        activation_id: id(activation),
        epoch,
    };
    let source = Cursor {
        origin: origin(3, 30),
        position: None,
    };
    seed_operation(
        id(OPERATION),
        origin(4, 90),
        Scope {
            organization: OrganizationScope::All,
            from_hour: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            to_hour: Utc.with_ymd_and_hms(2026, 1, 1, 1, 0, 0).unwrap(),
        },
        SourceContext {
            ordinary_certificate_id: id(5),
            cp_cursor: source,
            frozen_cut: source,
            hourly_body: None,
            prior_input_body: None,
        },
    )
}

fn receipt(operation: &Operation, kind: ArtifactKind) -> Receipt {
    let input = kind == ArtifactKind::SeedInput;
    Receipt {
        receipt_id: id(if input { 10 } else { 9 }),
        envelope: Envelope {
            binding: operation.binding(kind),
            cursor: if input {
                marker(operation).cut
            } else {
                operation.source.cp_cursor
            },
            row_count: 1,
            byte_count: 1,
            sha256: if input { [2; 32] } else { [1; 32] },
        },
    }
}

pub fn marker(operation: &Operation) -> Marker {
    Marker {
        operation_id: operation.operation_id,
        target: operation.target,
        source_sha256: [1; 32],
        input_sha256: [2; 32],
        cut: Cursor {
            origin: operation.target,
            position: None,
        },
        ledger_final_receipt_id: id(8),
        verified: true,
    }
}

/// The seed producer; `hold` answers the hold, `connected` is the
/// `budget_sampler` session the journal sees.
pub struct Seed {
    pub log: Log,
    pub hold: Result<(), Closed>,
    pub hang_apply: bool,
    pub close: Result<(), Closed>,
    pub connected: Arc<Mutex<bool>>,
}

impl Seed {
    fn connect(&self) {
        *self.connected.lock().expect("sampler") = true;
    }
}

pub fn window(
    operation: &Operation,
    ledger: &FinalLedgerReceipt,
) -> metrilark_metering::WindowConsistency {
    use metrilark_metering::{OriginIdentity, VerifiedSeed, WindowConsistency};
    WindowConsistency::VerifiedSeed(VerifiedSeed {
        operation_id: operation.operation_id,
        target: OriginIdentity {
            dataset_id: operation.target.dataset_id,
            activation_id: operation.target.activation_id,
            epoch: operation.target.epoch,
        },
        seed_receipt_id: id(9),
        input_receipt_id: id(10),
        marker_receipt_id: id(11),
        cp_snapshot_hash: ledger.counts_sha256,
        cut_txid: None,
        cut_seq: None,
        organization_scope: metrilark_metering::OrganizationScope::All,
        seed_image_window_units: -1,
        cp_seed_snapshot_plus_suffix: -1,
    })
}

impl SeedSteps for Seed {
    async fn hold_old_source(&mut self, operation: &Operation) -> Result<HeldSource, Closed> {
        self.log.push("hold");
        self.connect();
        self.hold.clone()?;
        Ok(HeldSource {
            source: receipt(operation, ArtifactKind::SeedSource),
            overlap: receipt(operation, ArtifactKind::SeedOverlap),
        })
    }
    async fn release_held(&mut self, _: &Operation, _: &HeldSource) -> Result<(), Closed> {
        self.log.push("release");
        self.connect();
        Ok(())
    }
    async fn final_staged(
        &mut self,
        operation: &Operation,
        _: &FinalLedgerReceipt,
    ) -> Result<StagedInput, Closed> {
        self.log.push("stage");
        self.connect();
        Ok(StagedInput {
            source: receipt(operation, ArtifactKind::SeedSource),
            input: receipt(operation, ArtifactKind::SeedInput),
            marker: marker(operation),
        })
    }
    async fn apply_verified(&mut self, operation: &Operation) -> Outcome {
        self.log.push("apply");
        if self.hang_apply {
            std::future::pending::<()>().await;
        }
        Outcome::Verified(marker(operation))
    }
    async fn read_verified(&mut self, operation: &Operation) -> Result<Marker, Closed> {
        self.log.push("read_verified");
        Ok(marker(operation))
    }
    async fn read_window(
        &mut self,
        op: &Operation,
        ledger: &FinalLedgerReceipt,
    ) -> Result<metrilark_metering::WindowConsistency, Closed> {
        self.log.push("read_window");
        Ok(window(op, ledger))
    }
    async fn replay_window(
        &mut self,
        op: &Operation,
        ledger: &FinalLedgerReceipt,
        _: Uuid,
    ) -> Result<(StagedInput, metrilark_metering::WindowConsistency), Closed> {
        self.log.push("confirm_window");
        Ok((
            StagedInput {
                source: receipt(op, ArtifactKind::SeedSource),
                input: receipt(op, ArtifactKind::SeedInput),
                marker: marker(op),
            },
            window(op, ledger),
        ))
    }
}

impl SeedSession for Seed {
    fn discard_session(&mut self) {
        let mut connected = self.connected.lock().expect("sampler");
        if *connected {
            self.log.push("discard");
            *connected = false;
        }
    }
    async fn close_session(&mut self) -> Result<(), Closed> {
        self.log.push("close_session");
        self.close.clone()?;
        *self.connected.lock().expect("sampler") = false;
        Ok(())
    }
}

/// A certificate of `bytes` post-promotion coverage.
pub fn certificate(bytes: u64) -> Certificate {
    Certificate {
        receipt_id: id(0xc1),
        receipt_sha256: [0xcd; 32],
        coverage_id: id(0xd1),
        coverage_sha256: [0xef; 32],
        coverage_bytes: bytes,
        coverage_rows: bytes / 100,
        kind: CertificateKind::MonotoneProcessed,
        closed_h: Some("1200".into()),
        surviving_txid: Some("1100".into()),
        surviving_seq: Some(110),
    }
}

/// Short deadlines, so a hanging fake stops a test in milliseconds.
pub const DEADLINES: Deadlines = Deadlines {
    provider_call: Duration::from_millis(200),
    readback: Duration::from_millis(200),
    drain_step: Duration::from_millis(200),
    capture: Duration::from_millis(200),
};

/// A node the provider has not touched.
pub fn open_node(slot: Slot) -> NodeFence {
    NodeFence {
        slot,
        tang_closed: false,
        ingress_closed: false,
        wireguard_removed: false,
        dns_withdrawn: false,
        powered_off: false,
        operation: None,
        rebuild: None,
    }
}

/// A node fenced by `operation`, as the failover leaves it.
pub fn fenced_node(slot: Slot, operation: Uuid) -> NodeFence {
    NodeFence {
        tang_closed: true,
        ingress_closed: true,
        wireguard_removed: true,
        dns_withdrawn: true,
        powered_off: true,
        operation: Some(operation),
        ..open_node(slot)
    }
}

/// The provider, the applications and the control plane of the operator.
pub struct Operator {
    pub log: Log,
    /// The two nodes as the provider reports them, slot a then slot b.
    pub nodes: [NodeFence; 2],
    /// The provider's answer to a fence request.
    pub fence_answer: Result<(), ProviderError>,
    /// Accept the fence request but leave the node as it was.
    pub fence_lies: bool,
    /// The fence request never answers (after it took effect, unless it lies).
    pub fence_hangs: bool,
    /// Accept the rebuild opening but leave the node as it was.
    pub rebuild_lies: bool,
    /// The rebuild WireGuard peers, slot a then slot b.
    pub peers: [RebuildPeer; 2],
    /// Accept the rebuild peer but leave the peers as they were.
    pub peer_lies: bool,
    /// The readmit brings the node's old key back instead of the new one.
    pub readmit_old_key: bool,
    pub sessions_left: u32,
    pub proof: Result<Certificate, Closed>,
    pub capture_hangs: bool,
    pub admission: Option<Marker>,
    pub pin: Option<Uuid>,
    pub lost_pin_reply: bool,
    pub forget_pin: bool,
}

impl Operator {
    pub fn new(log: Log) -> Self {
        Self {
            log,
            nodes: [open_node(Slot::A), open_node(Slot::B)],
            fence_answer: Ok(()),
            fence_lies: false,
            fence_hangs: false,
            rebuild_lies: false,
            peers: [RebuildPeer::default(); 2],
            peer_lies: false,
            readmit_old_key: false,
            sessions_left: 0,
            proof: Ok(certificate(64 * 1024 * 1024)),
            capture_hangs: false,
            admission: None,
            pin: None,
            lost_pin_reply: false,
            forget_pin: false,
        }
    }
    pub fn node(&mut self, slot: Slot) -> &mut NodeFence {
        &mut self.nodes[usize::from(slot == Slot::B)]
    }
}

impl ProviderFence for Operator {
    async fn read_fact(&mut self, slot: Slot, fact: Fact) -> Result<bool, ProviderError> {
        let node = *self.node(slot);
        Ok(match fact {
            Fact::TangClosed => node.tang_closed,
            Fact::IngressClosed => node.ingress_closed,
            Fact::WireguardRemoved => node.wireguard_removed,
            Fact::DnsWithdrawn => node.dns_withdrawn,
            Fact::PoweredOff => node.powered_off,
        })
    }
    async fn read_tags(&mut self, slot: Slot) -> Result<FenceTags, ProviderError> {
        let node = *self.node(slot);
        Ok(FenceTags {
            operation: node.operation,
            rebuild: node.rebuild,
        })
    }
    async fn read_rebuild_peer(&mut self, slot: Slot) -> Result<RebuildPeer, ProviderError> {
        Ok(self.peers[usize::from(slot == Slot::B)])
    }
    async fn fence(&mut self, slot: Slot, operation: Uuid) -> Result<(), ProviderError> {
        self.log.push("fence");
        self.fence_answer?;
        if !self.fence_lies {
            *self.node(slot) = fenced_node(slot, operation);
            self.peers[usize::from(slot == Slot::B)] = RebuildPeer::default();
        }
        if self.fence_hangs {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
        Ok(())
    }
    async fn open_for_rebuild(&mut self, slot: Slot, operation: Uuid) -> Result<(), ProviderError> {
        self.log.push("open_for_rebuild");
        if !self.rebuild_lies {
            let node = self.node(slot);
            node.powered_off = false;
            node.rebuild = Some(operation);
        }
        Ok(())
    }
    async fn admit_rebuild_peer(
        &mut self,
        slot: Slot,
        operation: Uuid,
    ) -> Result<(), ProviderError> {
        self.log.push("admit_rebuild_peer");
        if !self.peer_lies {
            self.peers[usize::from(slot == Slot::B)] = RebuildPeer {
                operation: Some(operation),
                new_key: true,
                old_key_absent: true,
                replication_only: true,
                long_term: false,
            };
        }
        Ok(())
    }
    async fn readmit(&mut self, slot: Slot, _: Uuid) -> Result<(), ProviderError> {
        self.log.push("readmit");
        let node = self.node(slot);
        node.tang_closed = false;
        node.wireguard_removed = false;
        node.operation = None;
        node.rebuild = None;
        self.peers[usize::from(slot == Slot::B)] = RebuildPeer {
            operation: None,
            new_key: !self.readmit_old_key,
            old_key_absent: !self.readmit_old_key,
            replication_only: false,
            long_term: true,
        };
        Ok(())
    }
}

impl Writers for Operator {
    async fn stop_applications(&mut self, _: Uuid) -> Result<(), WritersError> {
        self.log.push("stop_applications");
        Ok(())
    }
    async fn close_pools(&mut self, _: Uuid) -> Result<(), WritersError> {
        self.log.push("close_pools");
        Ok(())
    }
    async fn writer_sessions(&mut self) -> Result<u32, WritersError> {
        self.log.push("writer_sessions");
        Ok(self.sessions_left)
    }
}

impl PromotionProof for Operator {
    async fn capture(
        &mut self,
        _: &Operation,
        promotion: &PromotionReceipt,
    ) -> Result<Certificate, Closed> {
        self.log.push("capture");
        if self.capture_hangs {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
        assert_eq!(
            promotion.operation,
            id(OPERATION),
            "the proof of this promotion"
        );
        self.proof.clone()
    }
}

impl ControlPlaneReadback for Operator {
    async fn verified(&mut self, _: &Reserved) -> Result<bool, AllocatorError> {
        self.log.push("cp_readback");
        Ok(true)
    }
}

impl WindowPins for Operator {
    async fn read_pin(&mut self, _: &Operation) -> Result<Option<Uuid>, Closed> {
        self.log.push("read_pin");
        Ok(self.pin)
    }
    async fn publish_pin(&mut self, _: &Operation, pin: Uuid) -> Result<(), Closed> {
        self.log.push("publish_pin");
        if self.pin.is_some() {
            return Err(Closed::Conflict);
        }
        if !self.forget_pin {
            self.pin = Some(pin);
        }
        if self.lost_pin_reply {
            return Err(Closed::Session);
        }
        Ok(())
    }
}

impl AfterPublish for Operator {
    async fn ledger_restore(
        &mut self,
        operation: &Operation,
    ) -> Result<FinalLedgerReceipt, Stopped> {
        self.log.push("ledger_restore");
        Ok(FinalLedgerReceipt {
            receipt_id: id(8),
            operation_id: operation.operation_id,
            target: operation.target,
            cursor: Cursor {
                origin: operation.target,
                position: None,
            },
            counts_sha256: [3; 32],
        })
    }
    async fn open_admission(&mut self, marker: &Marker) -> Result<(), Stopped> {
        self.log.push("open_admission");
        self.admission = Some(marker.clone());
        Ok(())
    }
}

/// The node of the slot being rebuilt; `volume` is what its base backup
/// reports, `fail_basebackup` a crash after the wipe. The slot's record
/// directory is one path before and after the rebuild, as on a host.
pub struct Rebuild {
    pub log: Log,
    pub record_dir: PathBuf,
    pub volume: RebuiltVolume,
    pub fail_basebackup: Option<Stopped>,
}

impl SlotRebuild for Rebuild {
    async fn wipe(&mut self, _: Slot, _: Uuid) -> Result<(), Stopped> {
        self.log.push("wipe");
        match std::fs::remove_file(self.record_dir.join(RECORD_NAME)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(Stopped::Retry("wipe_io")),
        }
    }
    async fn basebackup(
        &mut self,
        slot: Slot,
        source: Slot,
        _: Uuid,
    ) -> Result<RebuiltVolume, Stopped> {
        self.log.push("basebackup");
        assert_ne!(slot, source, "a slot is never its own base");
        if let Some(crash) = self.fail_basebackup.take() {
            return Err(crash);
        }
        Ok(self.volume.clone())
    }
}
