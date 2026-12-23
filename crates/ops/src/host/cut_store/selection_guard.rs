//! Bind the transaction to the exact coverage already verified by Stored.
//! The peers read fixed files only. The request never supplies a header,
//! decoded manifest or path from which to construct a new proof.
use crate::host::cut_store::selection::{
    CLOSED, Digest, Directory, File, Hash, Read, Sha256, Slot, Stored, Uuid, io, refused,
    wire::{
        Duration, Mode, Phase, Result, SshNodes,
        remote::{Pair, RemoteRead},
    },
};
use crate::host::{
    cut_store::{self, Header, Hold},
    recovery::Endpoint,
};
use metrilark_metering::restore_position::MAX_PROOF_BODY_BYTES;
use tokio::time::{Instant, timeout_at};

/// Only the two inputs not already pinned by the source audit. These
/// fields cannot create a Stored proof or authorize a new operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadbackPin {
    receipt: Hash,
    bytes: u64,
}

impl ReadbackPin {
    fn new(receipt: &[u8], bytes: u64) -> Self {
        Self {
            receipt: Sha256::digest(receipt).into(),
            bytes,
        }
    }

    fn measurement(self, body: Hash) -> Hash {
        Sha256::new()
            .chain_update(b"metrilark-choice-cut-v1\0")
            .chain_update(self.receipt)
            .chain_update(self.bytes.to_be_bytes())
            .chain_update(body)
            .finalize()
            .into()
    }
}

fn measure(state: &File, uid: u32, id: Uuid) -> io::Result<Hash> {
    let (dir, pins) = Directory::store(state, uid, false)?;
    dir.sync()?;
    dir.space(&pins, 0)?;
    let name = id.to_string();
    let op = dir.find(&name)?.ok_or_else(refused)?;
    let small = |file: File| {
        let mut bytes = Vec::new();
        file.take(4097).read_to_end(&mut bytes)?;
        if bytes.is_empty() || bytes.len() > 4096 {
            return Err(refused());
        }
        Ok(bytes)
    };
    let receipt = small(pins.read(&name)?)?;
    if small(op.read(cut_store::RECEIPT)?)? != receipt {
        return Err(refused());
    }
    let mut body = op.read(cut_store::BODY)?.take(MAX_PROOF_BODY_BYTES + 1);
    let mut sha = Sha256::new();
    let mut buf = [0; 8192];
    let mut count = 0;
    loop {
        let size = body.read(&mut buf)?;
        if size == 0 {
            break;
        }
        count += size as u64;
        sha.update(&buf[..size]);
    }
    if count == 0 || count > MAX_PROOF_BODY_BYTES {
        return Err(refused());
    }
    Ok(ReadbackPin::new(&receipt, count).measurement(sha.finalize().into()))
}

pub(in crate::host::cut_store::selection::wire) fn check_cut(
    state: &File,
    uid: u32,
    slot: Slot,
    id: Uuid,
    expected: Hash,
) -> Result<()> {
    let ok = match slot {
        Slot::A => measure(state, uid, id).map_err(|_| CLOSED)? == expected,
        Slot::B => !Directory::claimed(state, uid, &id.to_string()).map_err(|_| CLOSED)?,
    };
    if !ok {
        return Err(CLOSED);
    }
    Ok(())
}

struct Remote {
    pair: Pair,
    key: Hash,
    deadline: Instant,
}

impl Remote {
    async fn acquire(nodes: &SshNodes, id: Uuid, key: Hash, cut: Hash) -> Result<Box<Self>> {
        let deadline = Instant::now() + Duration::from_secs(40);
        let pair = timeout_at(deadline, Pair::connect(nodes, id, Mode::Guard(cut)))
            .await
            .map_err(|_| CLOSED)??;
        let mut held = Box::new(Self {
            pair,
            key,
            deadline,
        });
        if held.pair.a.existing != Some(key)
            || held.pair.b.existing != Some(key)
            || held.pair.a.observed != held.pair.b.observed
            || held.pair.a.observed.is_none()
        {
            held.cancel().await;
            return Err(CLOSED);
        }
        held.turn(Phase::Verify).await?;
        Ok(held)
    }

    async fn cancel(&mut self) {
        tokio::join!(self.pair.a.cancel(), self.pair.b.cancel());
    }

    async fn turn(&mut self, phase: Phase) -> Result<()> {
        let Pair { a, b } = &mut self.pair;
        let result = timeout_at(self.deadline, async {
            tokio::try_join!(a.turn(phase, self.key, None), b.turn(phase, self.key, None))?;
            if a.child.try_wait().map_err(|_| CLOSED)?.is_some()
                || b.child.try_wait().map_err(|_| CLOSED)?.is_some()
            {
                return Err(CLOSED);
            }
            Ok(())
        })
        .await
        .unwrap_or(Err(CLOSED));
        if result.is_err() {
            self.cancel().await
        }
        result
    }

    async fn finish(mut self) -> Result<()> {
        self.turn(Phase::Committed).await?;
        let result = timeout_at(self.deadline, async {
            self.pair.b.close(self.key).await?;
            self.pair.a.close(self.key).await
        })
        .await
        .unwrap_or(Err(CLOSED));
        if result.is_err() {
            self.cancel().await
        }
        result
    }
}

enum Locks {
    Local(Box<(Hold, Header)>),
    Peers(Box<Remote>),
}

pub(crate) struct StepHold(Locks);

impl RemoteRead<'_> {
    pub(crate) async fn lock_comparison(
        &self,
        id: Uuid,
        pin: ReadbackPin,
        body: Hash,
    ) -> Result<StepHold> {
        lock_pair(
            self.nodes,
            id,
            self.record.installations,
            self.binding(id)?,
            pin,
            body,
        )
        .await
    }
}

// Both paths bind the original registrations and the independently
// recorded body digest before accepting a proof from either host.
async fn lock_pair(
    nodes: &SshNodes,
    id: Uuid,
    installations: Option<[Uuid; 2]>,
    key: Hash,
    pin: ReadbackPin,
    body: Hash,
) -> Result<StepHold> {
    let ids = [nodes.installation(Slot::A), nodes.installation(Slot::B)];
    if installations != Some(ids)
        || body == [0; 32]
        || pin.receipt == [0; 32]
        || pin.bytes == 0
        || pin.bytes > MAX_PROOF_BODY_BYTES
    {
        return Err(CLOSED);
    }
    let locks = Box::pin(Remote::acquire(nodes, id, key, pin.measurement(body))).await?;
    Ok(StepHold(Locks::Peers(locks)))
}

impl Stored<'_> {
    pub(crate) fn readback_pin(&self) -> Result<ReadbackPin> {
        let key = self.ledger_binding()?.ok_or(CLOSED)?;
        let manifest = self.proof.manifest;
        let receipt =
            cut_store::receipt(self.proof.header, manifest, Some(key)).map_err(|_| CLOSED)?;
        Ok(ReadbackPin::new(&receipt, manifest.bytes()))
    }

    pub(crate) async fn lock_step(&self, endpoint: Endpoint<'_>) -> Result<StepHold> {
        self.ledger_binding()?;
        let header = self.proof.header;
        let Some(chosen) = self.registered_ledger() else {
            return Ok(StepHold(Locks::Local(Box::new((
                self.relock().await?,
                header.clone(),
            )))));
        };
        let Endpoint::Remote(nodes, Slot::A) = endpoint else {
            return Err(CLOSED);
        };
        lock_pair(
            nodes,
            header.operation,
            chosen.0.installations,
            chosen.binding(header.operation)?,
            self.readback_pin()?,
            self.proof.manifest.sha256(),
        )
        .await
    }
}

impl StepHold {
    pub(crate) async fn cancel(self) {
        if let Locks::Peers(mut peers) = self.0 {
            peers.cancel().await
        }
    }

    pub(crate) async fn helper(&mut self) -> Result<()> {
        match &mut self.0 {
            Locks::Local(pair) => pair.0.check(&pair.1),
            Locks::Peers(peers) => peers.turn(Phase::Helper).await,
        }
    }

    pub(crate) async fn before_commit(&mut self) -> Result<()> {
        match &mut self.0 {
            Locks::Local(pair) => pair.0.check(&pair.1),
            Locks::Peers(peers) => peers.turn(Phase::BeforeCommit).await,
        }
    }

    /// Missing acknowledgements here are ambiguous. A new attempt must
    /// inspect the committed state, even when both pre-commit replies arrived.
    pub(crate) async fn committed(self) -> Result<()> {
        match self.0 {
            Locks::Local(pair) => pair.0.check(&pair.1),
            Locks::Peers(peers) => peers.finish().await,
        }
    }
}
