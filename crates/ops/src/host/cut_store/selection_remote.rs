//! Operator side. Only a live catalog result and a paused journal can
//! initiate writes. The inspection path can never send a prepare grant.
use crate::host::cut_store::selection::{
    ArchivePlan, CLOSED, DateTime, Hash, HostRecord, LedgerCopy, LedgerPin, ManifestHistory,
    ManifestSink, PlannedLedger, Projection, Record, Retained, S3LedgerArchive, Slot, Utc, Uuid,
    VersionedSource, peer, verified_copy,
    wire::{
        AsyncWriteExt, Duration, Grant, Mode, NodeStep, Offer, Open, Phase, Recheck, Reply, Result,
        SshNodes, VERSION, frame, hash, send, sequence, timeout, validate,
    },
};
use sqlx::PgPool;
use tokio::{
    io::AsyncReadExt,
    process::{Child, ChildStdin, ChildStdout},
};

#[path = "selection_guard.rs"]
pub(super) mod guard;

struct Session {
    child: Child,
    input: Option<ChildStdin>,
    output: ChildStdout,
    open: Open,
    host: HostRecord,
    existing: Option<Hash>,
    observed: Option<Box<Record>>,
    previous: Hash,
}

impl Session {
    async fn connect(
        nodes: &SshNodes,
        slot: Slot,
        operation: Uuid,
        session: Uuid,
        mode: Mode,
    ) -> Result<Self> {
        let installation = nodes.installation(slot);
        let open = Open {
            version: VERSION,
            environment: nodes.environment().to_owned(),
            slot: slot.as_str().to_owned(),
            installation,
            operation,
            session,
            mode,
        };
        open.check(slot, installation, operation)?;
        let mut child = nodes
            .session(slot, NodeStep::RecoveryChoice(slot), operation)
            .map_err(|_| CLOSED)?;
        let mut input = child.stdin.take().ok_or(CLOSED)?;
        let mut output = child.stdout.take().ok_or(CLOSED)?;
        send(&mut input, &open).await?;
        let offer: Offer = frame::read(&mut output).await.map_err(|_| CLOSED)?;
        let host = offer.check(&open)?;
        let observed = if mode != Mode::Retain {
            let record: Box<Record> = frame::read(&mut output).await.map_err(|_| CLOSED)?;
            if Some(validate(&record, &host, operation)?) != offer.existing
                || record.installed(slot) != Some(installation)
            {
                return Err(CLOSED);
            }
            Some(record)
        } else {
            None
        };
        Ok(Self {
            child,
            input: Some(input),
            output,
            open,
            host,
            existing: offer.existing,
            observed,
            previous: hash(&offer)?,
        })
    }

    async fn turn(&mut self, phase: Phase, digest: Hash, proposal: Option<&Record>) -> Result<()> {
        if (phase == Phase::Prepare) != proposal.is_some()
            || (self.open.mode != Mode::Retain
                && !sequence(self.host.slot, false, self.open.mode).contains(&phase)
                && !(matches!(self.open.mode, Mode::Guard(_)) && phase == Phase::Helper))
        {
            return Err(CLOSED);
        }
        let grant = Grant {
            previous: self.previous,
            nonce: Uuid::new_v4(),
            digest,
            phase,
        };
        let input = self.input.as_mut().ok_or(CLOSED)?;
        send(input, &grant).await?;
        if let Some(record) = proposal {
            send(input, record).await?;
        }
        if phase == Phase::Finish {
            input.shutdown().await.map_err(|_| CLOSED)?;
            drop(self.input.take());
        }
        let reply: Reply = frame::read(&mut self.output).await.map_err(|_| CLOSED)?;
        self.previous = reply.check(&grant)?;
        Ok(())
    }

    async fn close(&mut self, digest: Hash) -> Result<()> {
        self.turn(Phase::Finish, digest, None).await?;
        let slot = self.host.slot;
        let line = crate::host::steps::completion(
            slot,
            NodeStep::RecoveryChoice(slot),
            self.open.operation,
        );
        let expected = format!("{line}\n");
        let mut data = vec![0; expected.len()];
        self.output
            .read_exact(&mut data)
            .await
            .map_err(|_| CLOSED)?;
        if data != expected.as_bytes() {
            return Err(CLOSED);
        }
        frame::end(&mut self.output).await.map_err(|_| CLOSED)?;
        if !self.child.wait().await.map_err(|_| CLOSED)?.success() {
            return Err(CLOSED);
        }
        Ok(())
    }

    async fn cancel(&mut self) {
        drop(self.input.take());
        if timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
        }
    }
}

struct Pair {
    a: Session,
    b: Session,
}
impl Pair {
    async fn connect(nodes: &SshNodes, id: Uuid, mode: Mode) -> Result<Self> {
        if nodes.installation(Slot::A) == nodes.installation(Slot::B) {
            return Err(CLOSED);
        }
        let nonce = Uuid::new_v4();
        let mut a = Session::connect(nodes, Slot::A, id, nonce, mode).await?;
        match Session::connect(nodes, Slot::B, id, nonce, mode).await {
            Ok(b) => Ok(Self { a, b }),
            Err(err) => {
                a.cancel().await;
                Err(err)
            }
        }
    }

    async fn complete(&mut self, digest: Hash) -> Result<()> {
        self.a.turn(Phase::Verify, digest, None).await?;
        self.b.turn(Phase::Verify, digest, None).await?;
        self.b.close(digest).await?;
        self.a.close(digest).await
    }

    async fn retain(
        &mut self,
        registration: peer::Registration,
        pin: LedgerPin,
        check: &Recheck,
    ) -> Result<()> {
        let id = self.a.open.operation;
        let mut value = registration
            .build(&self.a.host, &self.b.host, id, pin)
            .map_err(|_| CLOSED)?;
        value.version = 3;
        value.installations = Some([self.a.open.installation, self.b.open.installation]);
        let key = validate(&value, &self.a.host, id)?;
        validate(&value, &self.b.host, id)?;
        match (self.a.existing, self.b.existing) {
            (Some(a), Some(b)) if a == key && b == key => {}
            (None, None) => {
                self.a.turn(Phase::Prepare, key, Some(&value)).await?;
                self.b.turn(Phase::Prepare, key, Some(&value)).await?;
                // Before each durable create, make the other locked peer
                // prove its expected state and recheck both PG sessions.
                for phase in [Phase::Reserve, Phase::Publish] {
                    self.b.turn(Phase::Empty, key, None).await?;
                    check.confirm().await.map_err(|_| CLOSED)?;
                    self.a.turn(phase, key, None).await?;
                }
                for phase in [Phase::Reserve, Phase::Publish] {
                    self.a.turn(Phase::Verify, key, None).await?;
                    check.confirm().await.map_err(|_| CLOSED)?;
                    self.b.turn(phase, key, None).await?;
                }
            }
            _ => return Err(CLOSED),
        }
        self.complete(key).await
    }
}

async fn exchange<T>(
    nodes: &SshNodes,
    id: Uuid,
    mode: Mode,
    action: impl AsyncFnOnce(&mut Pair) -> Result<T>,
) -> Result<T> {
    timeout(NodeStep::RecoveryChoice(Slot::A).deadline(), async {
        let mut pair = Pair::connect(nodes, id, mode).await?;
        let result = action(&mut pair).await;
        if result.is_err() {
            tokio::join!(pair.a.cancel(), pair.b.cancel());
        }
        result
    })
    .await
    .map_err(|_| CLOSED)?
}

/// Test installations only. Both nodes must be empty or both must hold
/// the exact prior choice. Never complete an interrupted one-sided claim.
pub async fn retain_remote(
    nodes: &SshNodes,
    id: Uuid,
    chosen: &PlannedLedger,
    journal: &PgPool,
) -> Result<()> {
    peer::with_registration(
        id,
        chosen,
        journal,
        async move |registration, pin, check| {
            let live = &check;
            exchange(nodes, id, Mode::Retain, async move |pair| {
                pair.retain(registration, pin, live).await
            })
            .await?;
            Ok(check)
        },
    )
    .await
}

async fn observe(nodes: &SshNodes, id: Uuid) -> Result<Box<Record>> {
    exchange(nodes, id, Mode::Inspect, async |pair| {
        let first = pair.a.observed.take().ok_or(CLOSED)?;
        let second = pair.b.observed.take().ok_or(CLOSED)?;
        if first != second {
            return Err(CLOSED);
        }
        pair.complete(first.digest().map_err(|_| CLOSED)?).await?;
        Ok(first)
    })
    .await
}

/// A read-only view authenticated by the two registered installations.
/// Neither a local root nor authority to reserve or publish is present.
pub(crate) struct RemoteRead<'a> {
    nodes: &'a SshNodes,
    record: Box<Record>,
    copy: LedgerCopy,
    projection: Projection,
}

impl<'a> RemoteRead<'a> {
    pub(crate) async fn open(
        nodes: &'a SshNodes,
        id: Uuid,
        expected: Option<Hash>,
        evidence: &(impl ManifestHistory + ManifestSink),
        versions: &dyn VersionedSource,
        archive: &S3LedgerArchive,
    ) -> Result<Box<Self>> {
        let record = Box::pin(observe(nodes, id)).await?;
        let key = record.digest().map_err(|_| CLOSED)?;
        if expected.is_some_and(|pin| pin != key) || record.ledger.point.expires_at <= Utc::now() {
            return Err(CLOSED);
        }
        let (copy, projection) =
            Box::pin(verified_copy(&record, evidence, versions, archive)).await?;
        let read = Box::new(Self {
            nodes,
            record,
            copy,
            projection,
        });
        Box::pin(read.confirm()).await?;
        Ok(read)
    }

    pub(crate) fn copy(&self) -> &LedgerCopy {
        &self.copy
    }

    pub(crate) fn binding(&self, id: Uuid) -> Result<Hash> {
        if self.record.operation != id || self.record.ledger.point.expires_at <= Utc::now() {
            return Err(CLOSED);
        }
        self.record.digest().map_err(|_| CLOSED)
    }

    async fn confirm(&self) -> Result<()> {
        let id = self.record.operation;
        if Box::pin(observe(self.nodes, id)).await? != self.record {
            return Err(CLOSED);
        }
        self.binding(id)?;
        Ok(())
    }

    pub(crate) async fn load_plan(
        &self,
        archive: &S3LedgerArchive,
        sealed: DateTime<Utc>,
    ) -> Result<Option<ArchivePlan>> {
        Box::pin(self.confirm()).await?;
        let plan = self
            .projection
            .plan(archive, self.copy(), sealed)
            .await
            .map_err(|_| CLOSED)?;
        Box::pin(self.confirm()).await?;
        Ok(plan)
    }

    pub(crate) async fn replay_suffix(
        &self,
        archive: &S3LedgerArchive,
        count: usize,
    ) -> Result<Option<ArchivePlan>> {
        Box::pin(self.confirm()).await?;
        let plan = self
            .projection
            .suffix(archive, self.copy(), count)
            .await
            .map_err(|_| CLOSED)?;
        Box::pin(self.confirm()).await?;
        Ok(plan)
    }
}

/// Read-only cross-check after a restart. No local node handle, catalog
/// lookup or caller-supplied choice is involved. The result is not a cut
/// authorization: the actual write path still requires its locked roots.
pub async fn inspect_remote(
    nodes: &SshNodes,
    id: Uuid,
    evidence: &(impl ManifestHistory + ManifestSink),
    versions: &dyn VersionedSource,
    archive: &S3LedgerArchive,
) -> Result<LedgerPin> {
    let read = Box::pin(RemoteRead::open(
        nodes, id, None, evidence, versions, archive,
    ))
    .await?;
    Ok(read.copy().pin().clone())
}

/// Tie the complete readback to the local locked path used by recovery.
pub async fn confirm_remote(nodes: &SshNodes, id: Uuid, retained: &Retained) -> Result<()> {
    let key = retained.binding(id)?;
    let record = Box::pin(observe(nodes, id)).await?;
    if record.digest().map_err(|_| CLOSED)? != key || retained.binding(id)? != key {
        return Err(CLOSED);
    }
    Ok(())
}
