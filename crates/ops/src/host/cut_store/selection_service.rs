//! Private node side for the isolated transport drill. There is deliberately
//! no routing from the installed host binary to this function.
use crate::host::cut_store::selection::{
    CLOSED, Directory, Hash, HostRecord, Node, Pending, Record, RecordLock, SESSION, Uuid,
    installation, read,
    wire::{
        AsyncRead, AsyncWrite, AsyncWriteExt, Duration, Grant, Mode, NodeStep, Offer, Open, Phase,
        Reply, Result, frame, hash, remote, send, sequence, timeout, validate,
    },
};

struct Locked<'a> {
    node: &'a Node,
    change: crate::host::node::SlotChange,
    lock: RecordLock,
    host: HostRecord,
    id: Uuid,
    installation: Uuid,
}

impl<'a> Locked<'a> {
    fn take(node: &'a Node, id: Uuid, installation: Uuid) -> Result<Self> {
        let change = node.changing_slot()?;
        let lock = node.store().lock().map_err(|_| CLOSED)?;
        let host = lock.read().map_err(|_| CLOSED)?.ok_or(CLOSED)?;
        if host.slot != node.slot {
            return Err(CLOSED);
        }
        let held = Self {
            node,
            change,
            lock,
            host,
            id,
            installation,
        };
        held.check()?;
        Ok(held)
    }

    fn check(&self) -> Result<()> {
        if installation(self.change.directory(), self.node.state_owner()).map_err(|_| CLOSED)?
            != Some(self.installation)
            || self.node.marker(SESSION)?.is_some()
            || self.lock.read().map_err(|_| CLOSED)?.as_ref() != Some(&self.host)
        {
            return Err(CLOSED);
        }
        Ok(())
    }

    fn inspect(&self) -> Result<Option<Hash>> {
        self.check()?;
        let directory = self.change.directory();
        let owner = self.node.state_owner();
        let existing = read(directory, owner, &self.host, self.id).map_err(|_| CLOSED)?;
        match existing {
            Some(record) => validate(&record, &self.host, self.id).map(Some),
            None if Directory::claimed(directory, owner, &self.id.to_string())
                .map_err(|_| CLOSED)? =>
            {
                Err(CLOSED)
            }
            None => Ok(None),
        }
    }

    async fn run(
        &self,
        open: &Open,
        input: &mut (impl AsyncRead + Unpin),
        out: &mut (impl AsyncWrite + Unpin),
    ) -> Result<()> {
        let offer = Offer {
            request: hash(open)?,
            nonce: Uuid::new_v4(),
            host: String::from_utf8(self.host.encode()).map_err(|_| CLOSED)?,
            existing: self.inspect()?,
        };
        offer.check(open)?;
        let mut previous = hash(&offer)?;
        send(out, &offer).await?;
        if open.mode != Mode::Retain {
            let record = read(
                self.change.directory(),
                self.node.state_owner(),
                &self.host,
                self.id,
            )
            .map_err(|_| CLOSED)?
            .ok_or(CLOSED)?;
            if Some(validate(&record, &self.host, self.id)?) != offer.existing {
                return Err(CLOSED);
            }
            send(out, &record).await?;
        }
        let mut digest = offer.existing;
        let mut pending = None;
        let mut proposed = None;
        let mut phases = sequence(self.host.slot, offer.existing.is_none(), open.mode).iter();
        let mut next = phases.next();
        while let Some(&expected) = next {
            let grant: Grant = frame::read(input).await.map_err(|_| CLOSED)?;
            // A helper runs in its own CP session. It can ask for fresh
            // evidence only between the initial proof and the commit.
            let phase = if expected == Phase::BeforeCommit && grant.phase == Phase::Helper {
                Phase::Helper
            } else {
                next = phases.next();
                expected
            };
            grant.check(previous, phase, digest)?;
            self.check()?;
            match phase {
                Phase::Prepare => {
                    let record: Record = frame::read(input).await.map_err(|_| CLOSED)?;
                    let key = validate(&record, &self.host, self.id)?;
                    if key != grant.digest
                        || record.installed(self.host.slot) != Some(self.installation)
                        || self.inspect()?.is_some()
                    {
                        return Err(CLOSED);
                    }
                    pending = Some(
                        Pending::new(self.change.directory(), self.node.state_owner(), &record)
                            .map_err(|_| CLOSED)?,
                    );
                    proposed = Some(record);
                    digest = Some(key);
                }
                Phase::Empty => {
                    if self.inspect()?.is_some() {
                        return Err(CLOSED);
                    }
                }
                Phase::Reserve | Phase::Publish => {
                    if validate(proposed.as_ref().ok_or(CLOSED)?, &self.host, self.id)?
                        != grant.digest
                        || Directory::claimed(
                            self.change.directory(),
                            self.node.state_owner(),
                            &self.id.to_string(),
                        )
                        .map_err(|_| CLOSED)?
                    {
                        return Err(CLOSED);
                    }
                    if phase == Phase::Reserve {
                        if self.inspect()?.is_some() {
                            return Err(CLOSED);
                        }
                        pending
                            .as_ref()
                            .ok_or(CLOSED)?
                            .reserve()
                            .map_err(|_| CLOSED)?;
                    } else {
                        pending
                            .take()
                            .ok_or(CLOSED)?
                            .publish()
                            .map_err(|_| CLOSED)?;
                        if self.inspect()? != digest {
                            return Err(CLOSED);
                        }
                    }
                }
                Phase::Verify
                | Phase::Helper
                | Phase::BeforeCommit
                | Phase::Committed
                | Phase::Finish => {
                    if phase == Phase::Finish {
                        frame::end(input).await.map_err(|_| CLOSED)?;
                    }
                    if self.inspect()? != digest {
                        return Err(CLOSED);
                    }
                    if let Mode::Guard(expected) = open.mode {
                        remote::guard::check_cut(
                            self.change.directory(),
                            self.node.state_owner(),
                            self.host.slot,
                            self.id,
                            expected,
                        )?;
                    }
                }
            }
            self.check()?;
            let reply = Reply {
                request: hash(&grant)?,
                nonce: Uuid::new_v4(),
            };
            previous = hash(&reply)?;
            send(out, &reply).await?;
        }
        Ok(())
    }
}

/// One authenticated test channel. The fixture supplies this node's
/// registration from its own installation, never from the wire. The
/// operation comes from the fixed command grammar on the SSH channel.
pub async fn serve_test_node(
    node: &Node,
    installation: Uuid,
    operation: Uuid,
    input: &mut (impl AsyncRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
) -> Result<()> {
    timeout(Duration::from_secs(45), async {
        let open: Open = frame::read(input).await.map_err(|_| CLOSED)?;
        open.check(node.slot, installation, operation)?;
        let held = Locked::take(node, operation, installation)?;
        held.run(&open, input, output).await?;
        drop(held);
        let step = NodeStep::RecoveryChoice(node.slot);
        let line = crate::host::steps::completion(node.slot, step, operation);
        output
            .write_all(format!("{line}\n").as_bytes())
            .await
            .map_err(|_| CLOSED)?;
        output.flush().await.map_err(|_| CLOSED)
    })
    .await
    .map_err(|_| CLOSED)?
}
