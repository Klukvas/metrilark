//! An operator cannot construct the original operation until the worker
//! identifies the ordinary certificate. This exchange starts only that
//! reader, without an actor, a seed reservation or a sampler connection.
use super::{
    Closed, Endpoint, Login, Node, NodePaths, Program, RecoveryHold, Registration, Slot, Stdio,
    WORKER_UID, file, session, wire,
};
use crate::fencing::node_step::NodeStep;
use metrilark_ingestion::{actor_socket, budget_sampler::seed::Cursor};
use metrilark_metering::restore_capture::{RecoverySeal, recovery_seal};
use serde::{Deserialize, Serialize};
use std::{
    os::{fd::OwnedFd, unix::net::UnixStream as Pair},
    path::Path,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, net::UnixStream, time::timeout};
use uuid::Uuid;

const LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    version: u8,
    environment: String,
    slot: String,
    volume: Uuid,
    nonce: Uuid,
    operation: Uuid,
    pause: Uuid,
    cursor: Cursor,
}

impl Probe {
    fn check(&self, slot: Slot, operation: Uuid) -> Result<(), Closed> {
        self.cursor.validate()?;
        if self.version != 1
            || self.environment != "test"
            || self.slot != slot.as_str()
            || slot != Slot::A
            || self.volume.is_nil()
            || self.nonce.is_nil()
            || self.pause.is_nil()
            || self.operation.is_nil()
            || self.operation != operation
            || self.cursor.position.is_none()
            || self.cursor.origin.epoch != 1
        {
            return Err(Closed::Provenance);
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    request: Probe,
    seal: RecoverySeal,
}

impl Reply {
    fn check(&self, request: &Probe) -> Result<(), Closed> {
        let seal = &self.seal;
        let src = request.cursor.origin;
        if self.request != *request
            || (seal.dataset_id, seal.activation_id, seal.epoch)
                != (src.dataset_id, src.activation_id, src.epoch)
            || request.cursor.position.map(|p| (p.txid, p.seq)) != Some(seal.cursor)
            || seal.certificate_id.is_nil()
            || seal.certificate_sha256 == [0; 32]
            || seal.snapshot_sha256 == [0; 32]
            || seal.certificate_cursor > seal.cursor
            || seal.continuity_id.is_nil()
        {
            return Err(Closed::Conflict);
        }
        Ok(())
    }
}

/// A child can open the worker pool only after authenticating the parent.
#[derive(Debug)]
pub struct ProbeWorker {
    socket: UnixStream,
    request: Probe,
}

impl ProbeWorker {
    pub async fn accept() -> Result<Self, Closed> {
        if !cfg!(target_os = "linux") || rustix::process::geteuid().as_raw() != WORKER_UID {
            return Err(Closed::Session);
        }
        let stdin = actor_socket::stdin_socket().map_err(|_| Closed::Session)?;
        let mut socket = UnixStream::from_std(stdin).map_err(|_| Closed::Session)?;
        // Set before the parent check below, which then also refuses a
        // launcher that died first (item 2).
        metrilark_ingestion::budget_sampler::seed::sink_actor::launch::die_with_parent()?;
        let peer = socket.peer_cred().map_err(|_| Closed::Session)?;
        let parent = rustix::process::getppid()
            .ok_or(Closed::Session)?
            .as_raw_nonzero()
            .get();
        if peer.uid() != 0 || peer.pid() != Some(parent) {
            return Err(Closed::Session);
        }
        let request = timeout(LIMIT, async {
            let p: Probe = wire::read(&mut socket).await?;
            wire::end(&mut socket).await?;
            p.check(Slot::parse(&p.slot).ok_or(Closed::Session)?, p.operation)?;
            Ok::<_, Closed>(p)
        })
        .await
        .map_err(|_| Closed::Session)??;
        Ok(Self { socket, request })
    }

    pub async fn reply(mut self, pool: &sqlx::PgPool) -> Result<(), Closed> {
        if pool.connect_options().get_username() != Login::Ledger.user()
            || pool.connect_options().get_options().is_some()
        {
            return Err(Closed::Session);
        }
        let seal = recovery_seal(pool)
            .await
            .map_err(|_| Closed::CpUnavailable)?;
        let answer = Reply {
            request: self.request.clone(),
            seal,
        };
        answer.check(&self.request)?;
        wire::write(&mut self.socket, &answer).await?;
        self.socket.shutdown().await.map_err(|_| Closed::Session)
    }
}

async fn local(node: &Node, hold: &RecoveryHold, p: Probe) -> Result<Reply, Closed> {
    let (config, _) = Registration::load(node.slot)?;
    if config.environment != "test" {
        return Err(Closed::Session);
    }
    let lock = hold.record();
    let record = lock
        .read()
        .map_err(|_| Closed::Session)?
        .ok_or(Closed::Provenance)?;
    let origin = p.cursor.origin;
    if record.slot != node.slot
        || !session::bootstrap_record(&record, p.volume)
        || record.dataset != origin.dataset_id
        || record.activation != origin.activation_id
    {
        return Err(Closed::Provenance);
    }
    file(
        Path::new(Login::Ledger.password_file()),
        WORKER_UID,
        &[0o400],
    )?;
    let (parent, worker) = Pair::pair().map_err(|_| Closed::Session)?;
    parent.set_nonblocking(true).map_err(|_| Closed::Session)?;
    let mut socket = UnixStream::from_std(parent).map_err(|_| Closed::Session)?;
    let mut command = config.base_command(Program::WorkerSeal)?;
    command
        .arg("recovery-probe")
        .stdin(Stdio::from(OwnedFd::from(worker)));
    let mut child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| Closed::Session)?;
    timeout(LIMIT, async {
        wire::write(&mut socket, &p).await?;
        socket.shutdown().await.map_err(|_| Closed::Session)?;
        let reply: Reply = wire::read(&mut socket).await?;
        wire::end(&mut socket).await?;
        if !child.wait().await.map_err(|_| Closed::Session)?.success()
            || lock.read().map_err(|_| Closed::Session)?.as_ref() != Some(&record)
        {
            return Err(Closed::Conflict);
        }
        reply.check(&p)?;
        Ok(reply)
    })
    .await
    .map_err(|_| Closed::Session)?
}

pub(in crate::host) async fn probe_node(
    node: &Node,
    hold: &RecoveryHold,
    operation: Uuid,
) -> Result<(), Closed> {
    let p = timeout(LIMIT, async {
        let mut input = tokio::io::stdin();
        let request = wire::read(&mut input).await?;
        wire::end(&mut input).await?;
        Ok::<Probe, Closed>(request)
    })
    .await
    .map_err(|_| Closed::Session)??;
    p.check(node.slot, operation)?;
    let reply = local(node, hold, p).await?;
    let mut out = tokio::io::stdout();
    wire::write(&mut out, &reply).await?;
    out.flush().await.map_err(|_| Closed::Session)
}

pub(crate) async fn read_seal(
    endpoint: Endpoint<'_>,
    operation: Uuid,
    pause: Uuid,
    cursor: Cursor,
    volume: Uuid,
) -> Result<RecoverySeal, Closed> {
    let slot = match endpoint {
        Endpoint::Local(slot) => slot,
        Endpoint::Remote(nodes, slot) if nodes.environment() == "test" => slot,
        _ => return Err(Closed::Session),
    };
    let p = Probe {
        version: 1,
        environment: "test".into(),
        slot: slot.as_str().to_owned(),
        volume,
        nonce: Uuid::new_v4(),
        operation,
        pause,
        cursor,
    };
    p.check(slot, operation)?;
    match endpoint {
        Endpoint::Local(_) => {
            let node = Node::load(&NodePaths::production()).map_err(|_| Closed::Session)?;
            let hold = RecoveryHold::local(&node, slot)?;
            Ok(local(&node, &hold, p).await?.seal)
        }
        Endpoint::Remote(nodes, _) => {
            let step = NodeStep::RecoveryProbe(slot);
            session::exchange(nodes, slot, step, operation, p, async |reader, p| {
                let reply: Reply = wire::read(reader).await?;
                session::finish(reader, slot, step, operation).await?;
                reply.check(&p)?;
                Ok(reply.seal)
            })
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_only_accepts_its_own_original_activation_and_position() {
        let job = super::super::tests::job();
        let id = job.op.operation_id;
        let p = Probe {
            version: 1,
            environment: "test".into(),
            slot: Slot::A.as_str().into(),
            volume: Uuid::new_v4(),
            nonce: Uuid::new_v4(),
            operation: id,
            pause: Uuid::new_v4(),
            cursor: job.op.source.cp_cursor,
        };
        assert!(p.check(Slot::A, id).is_ok());
        assert!(p.check(Slot::B, id).is_err());
        assert!(p.check(Slot::A, Uuid::new_v4()).is_err());
        for case in 0..7 {
            let mut bad = p.clone();
            match case {
                0 => bad.environment = "production".into(),
                1 => bad.nonce = Uuid::nil(),
                2 => bad.pause = Uuid::nil(),
                3 => bad.cursor.position = None,
                4 => bad.cursor.origin.epoch = 2,
                5 => bad.volume = Uuid::nil(),
                _ => bad.version += 1,
            }
            assert!(bad.check(Slot::A, id).is_err());
        }
        let origin = p.cursor.origin;
        let pos = p.cursor.position.expect("fixture");
        let hour = job.op.scope.from_hour;
        let seal = RecoverySeal {
            dataset_id: origin.dataset_id,
            activation_id: origin.activation_id,
            epoch: origin.epoch,
            certificate_id: job.op.source.ordinary_certificate_id,
            cursor: (pos.txid, pos.seq),
            certificate_cursor: (pos.txid, pos.seq),
            certificate_sha256: [1; 32],
            snapshot_sha256: [2; 32],
            sealed_until: hour - chrono::Duration::hours(1),
            processed_until: hour + chrono::Duration::minutes(10),
            ordinary_until: hour,
            floor_p: hour,
            continuity_id: Uuid::new_v4(),
        };
        for case in 0..10 {
            let mut r = Reply {
                request: p.clone(),
                seal: seal.clone(),
            };
            match case {
                0 => (),
                1 => r.request.pause = Uuid::new_v4(),
                2 => r.request.nonce = Uuid::new_v4(),
                3 => r.seal.activation_id = Uuid::new_v4(),
                4 => r.seal.cursor.1 += 1,
                5 => r.seal.certificate_cursor.0 += 1,
                6 => r.seal.certificate_sha256 = [0; 32],
                7 => r.seal.snapshot_sha256 = [0; 32],
                8 => r.seal.certificate_id = Uuid::nil(),
                _ => r.seal.continuity_id = Uuid::nil(),
            }
            assert_eq!(r.check(&p).is_ok(), case == 0);
        }
    }
}
